package main

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"regexp"
	"slices"
	"strings"
	"time"

	"go.mau.fi/whatsmeow"
	"go.mau.fi/whatsmeow/proto/waE2E"
	"go.mau.fi/whatsmeow/types"
	"google.golang.org/protobuf/proto"
)

type guhaTrial struct {
	Production  bool
	Chat        string
	Senders     []string
	LinuxBinary string
	LinuxConfig string
	Storage     string
	Outbox      string
}

var trialPlatforms = []string{"Orca", "OpenBot", "Rakazo"}
var trialMessageID = regexp.MustCompile("^[A-Za-z0-9-]{1,100}$")

func openGuha(path, chat string) (*guhaTrial, error) {
	if path == "" {
		return nil, nil
	}
	data, err := os.ReadFile(path)
	if err != nil {
		return nil, err
	}
	var config guhaTrial
	if err = json.Unmarshal(bytes.TrimPrefix(data, []byte{0xef, 0xbb, 0xbf}), &config); err != nil {
		return nil, err
	}
	deliveryChat, jidErr := types.ParseJID(config.Chat)
	if jidErr != nil || deliveryChat.Server != types.GroupServer || (chat == "" && !config.Production) || len(config.Senders) == 0 || !filepath.IsAbs(config.Storage) || !filepath.IsAbs(config.Outbox) || !filepath.IsAbs(config.LinuxBinary) || !filepath.IsAbs(config.LinuxConfig) {
		return nil, fmt.Errorf("invalid owner-scoped Guha trial configuration")
	}
	return &config, nil
}
func (g *guhaTrial) accepts(e envelope) bool {
	if g == nil || e.ChatJID != g.Chat || !slices.Contains(g.Senders, e.Sender) || e.Edited {
		return false
	}
	return e.Media || strings.TrimSpace(e.Text) != ""
}
func (g *guhaTrial) id(e envelope) (string, error) {
	id := strings.TrimPrefix(e.ID, "wa-"+g.Chat+"-")
	if id == e.ID || !trialMessageID.MatchString(id) {
		return "", fmt.Errorf("invalid Guha trial message ID")
	}
	return id, nil
}
func (g *guhaTrial) capture(e envelope, size uint64, download func(whatsmeow.File) error) (string, error) {
	id, err := g.id(e)
	if err != nil {
		return "", err
	}
	if size == 0 || size > maxPDFBytes {
		return "", fmt.Errorf("invalid trial PDF size")
	}
	dir := filepath.Join(g.Storage, "incoming")
	if err = os.MkdirAll(dir, 0700); err != nil {
		return "", err
	}
	path := filepath.Join(dir, id+".pdf")
	if _, err = os.Stat(path); err == nil {
		return path, nil
	}
	f, err := os.CreateTemp(dir, "packing-*.pending")
	if err != nil {
		return "", err
	}
	defer os.Remove(f.Name())
	err = download(boundedPDFFile{f})
	closeErr := f.Close()
	if err != nil {
		return "", err
	}
	if closeErr != nil {
		return "", closeErr
	}
	if err = os.Rename(f.Name(), path); err != nil {
		return "", err
	}
	return path, nil
}
func (g *guhaTrial) process(ctx context.Context, e envelope) (string, error) {
	id, err := g.id(e)
	if err != nil {
		return "", err
	}
	payload := map[string]any{
		"id": id, "chat": e.ChatJID, "sender": e.Sender, "text": e.Text,
		"edited": e.Edited, "forwarded": e.Forwarded, "quoted": e.Quoted,
	}
	if prefix := "wa-" + g.Chat + "-"; strings.HasPrefix(e.QuotedID, prefix) {
		if quoted := strings.TrimPrefix(e.QuotedID, prefix); trialMessageID.MatchString(quoted) {
			payload["quoted_id"] = quoted
		}
	}
	ctx, cancel := context.WithTimeout(ctx, 120*time.Second)
	defer cancel()
	if e.Media && e.TrialPDF == "" {
		replies := map[string]string{"_status": "clarification"}
		for _, p := range trialPlatforms {
			replies[p] = "❓ *PACKING LIST NEEDS REVIEW · Guha · " + p + "*\nPlease resend the packing list as a readable PDF."
		}
		return "trial", g.publish(e, replies)
	}
	if e.Media { payload["pdf"] = e.TrialPDF }
	body, _ := json.Marshal(payload)
	cmd := exec.CommandContext(ctx, g.LinuxBinary, "whatsapp-trial", g.LinuxConfig)
	cmd.Stdin = bytes.NewReader(body)
	cmd.Stderr = os.Stderr
	raw, err := cmd.Output()
	if err != nil {
		return "", err
	}
	var replies map[string]string
	if err = json.Unmarshal(raw, &replies); err != nil {
		return "", err
	}
	return "trial", g.publish(e, replies)
}

func (g *guhaTrial) publish(e envelope, replies map[string]string) error {
	key := sha256.Sum256([]byte(e.ID))
	folder := filepath.Join(g.Outbox, hex.EncodeToString(key[:]))
	if err := os.MkdirAll(folder, 0700); err != nil {
		return err
	}
	status := replies["_status"]
	if status != "delivery_verified" && status != "clarification" {
		status = "delivery_unverified"
	}
	for _, p := range trialPlatforms {
		if p != "Rakazo" {
            if err := os.WriteFile(filepath.Join(folder, p+".withdrawn"), nil, 0600); err != nil { return err }
            continue
        }
		if replies[p] == "" { return fmt.Errorf("missing %s trial reply", p) }
		if err := os.WriteFile(filepath.Join(folder, p+".status"), []byte(status), 0600); err != nil {
			return err
		}
		if source := replies["_resolved_"+p]; source != "" {
			if err := os.WriteFile(filepath.Join(folder, p+".resolved"), []byte(source), 0600); err != nil {
				return err
			}
		}
		file := filepath.Join(folder, p+".ready")
		content, _ := json.Marshal(replies[p])
		tmp := file + ".pending"
		if err := os.WriteFile(tmp, content, 0600); err != nil {
			return err
		}
		if err := os.Rename(tmp, file); err != nil {
			return err
		}
	}
	return nil
}
func (g *guhaTrial) send(ctx context.Context, cli *whatsmeow.Client, j job) error {
	id, err := g.id(j.Body)
	if err != nil {
		return err
	}
	directive, telemetry, _ := strings.Cut(j.Action.Text, "\n")
	prefix, suffix, mime := "guha-xlsx:", ".xlsx", "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"
	kind, heading := "Master Allocation", "📎 *ALLOCATION EXCEL READY"
	if strings.HasPrefix(directive, "guha-proforma:") {
		prefix, suffix, mime = "guha-proforma:", ".pdf", "application/pdf"
		kind, heading = "Gold Proforma Draft", "🧾 *PROFORMA DRAFT READY"
	}
	p := strings.TrimPrefix(directive, prefix)
	if !slices.Contains(trialPlatforms, p) || p != j.Action.Platform || j.Chat != g.Chat {
		return fmt.Errorf("invalid Excel file reply")
	}
	path := filepath.Join(g.Storage, "files", id, p+suffix)
	st, err := os.Stat(path)
	if err != nil {
		return err
	}
	if st.Size() <= 0 || st.Size() > 16<<20 {
		return fmt.Errorf("invalid Excel size")
	}
	data, err := os.ReadFile(path)
	if err != nil {
		return err
	}
	ctx, cancel := context.WithTimeout(ctx, 45*time.Second)
	defer cancel()
	media, err := cli.Upload(ctx, data, whatsmeow.MediaDocument)
	if err != nil {
		return err
	}
	chat, err := types.ParseJID(j.Chat)
	if err != nil {
		return err
	}
	name := p + " - " + kind + suffix
	caption := heading + " · Guha · " + p + "*"
	if footer := strings.TrimSpace(telemetry); footer != "" {
		caption += "\n\n" + strings.ReplaceAll(footer, "AI tokens not yet reported", "0 AI tokens")
	}
	m := &waE2E.DocumentMessage{URL: proto.String(media.URL), DirectPath: proto.String(media.DirectPath), MediaKey: media.MediaKey,
		FileSHA256: media.FileSHA256, FileEncSHA256: media.FileEncSHA256, FileLength: proto.Uint64(media.FileLength),
		Mimetype: proto.String(mime), FileName: proto.String(name), Caption: proto.String(caption),
		ContextInfo: &waE2E.ContextInfo{StanzaID: proto.String(j.ID), Participant: proto.String(j.Sender), QuotedMessage: &waE2E.Message{Conversation: proto.String(j.Body.Text)}}}
	_, err = cli.SendMessage(ctx, chat, &waE2E.Message{DocumentMessage: m}, whatsmeow.SendRequestExtra{ID: j.Action.MessageID})
	return err
}

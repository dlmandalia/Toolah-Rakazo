// Bullion prototype: one dedicated WhatsApp identity, direct and group conversations.
package main

import (
	"bytes"
	"context"
	"crypto/rand"
	"encoding/hex"
	"encoding/json"
	"flag"
	"fmt"
	_ "github.com/mattn/go-sqlite3"
	"github.com/mdp/qrterminal/v3"
	"go.mau.fi/whatsmeow"
	"go.mau.fi/whatsmeow/store/sqlstore"
	"go.mau.fi/whatsmeow/types"
	"go.mau.fi/whatsmeow/types/events"
	"os"
	"os/exec"
	"os/signal"
	"path/filepath"
	"runtime"
	"strings"

	"sync"
	"time"
)

func conversation(server string) bool {
	switch server {
	case types.GroupServer, types.DefaultUserServer, types.HiddenUserServer, types.LegacyUserServer, types.HostedServer, types.HostedLIDServer:
		return true
	}
	return false
}

type envelope struct {
	BotMentioned bool             `json:"bot_mentioned,omitempty"`
	ChatJID      string           `json:"chat_jid,omitempty"`
	QuotedID     string           `json:"quoted_id,omitempty"`
	Document     *documentContext `json:"document_context,omitempty"`
	Evidence     *evidence        `json:"evidence,omitempty"`
	BookingDate  string           `json:"booking_date,omitempty"`
	ID           string           `json:"id"`
	Chat         string           `json:"chat"`
	Sender       string           `json:"sender"`
	Text         string           `json:"text"`
	Edited       bool             `json:"edited"`
	Quoted       bool             `json:"quoted"`
	Forwarded    bool             `json:"forwarded,omitempty"`
	Media        bool             `json:"media,omitempty"`
	TrialPDF     string           `json:"trial_pdf,omitempty"`
	GuhaDelivery bool             `json:"guha_delivery,omitempty"`
}

func process(engine, ledger, router string, e envelope) (string, error) {
	b, err := json.Marshal(e)
	if err != nil {
		return "", err
	}
	ctx, cancel := context.WithTimeout(context.Background(), 90*time.Second)
	defer cancel()
	cmd := exec.CommandContext(ctx, engine, "process", ledger)
	if router != "" {
		cmd = exec.CommandContext(ctx, router)
	}
	cmd.Stdin = bytes.NewReader(b)
	cmd.Stderr = os.Stderr
	out, err := cmd.Output()
	if err != nil && len(out) == 0 {
		return "", fmt.Errorf("engine failed: %w", err)
	}
	var res struct {
		Status   string `json:"status"`
		Response string `json:"group_response"`
	}
	if err = json.Unmarshal(out, &res); err != nil {
		return "", err
	}
	fmt.Println(res.Status)
	return res.Response, nil
}
func run() error {
	exe, err := os.Executable()
	if err != nil {
		return err
	}
	local, err := os.UserCacheDir()
	if err != nil {
		return err
	}
	dir := filepath.Join(local, "Toolah-Rakazo", "whatsapp")
	stateDir := flag.String("state-dir", dir, "WhatsApp session directory")
	queuePath := flag.String("queue-path", "", "separate outbox database for a scoped trial")
	suffix := ""
	if runtime.GOOS == "windows" { suffix = ".exe" }
	engine := flag.String("engine", filepath.Join(filepath.Dir(exe), "bullion-demo" + suffix), "Rust executable")
	router := flag.String("router", "", "absolute path to the shared three-platform router")
	dedicated := flag.Bool("dedicated", false, "respond to incoming messages in all direct and group chats")
	pair := flag.Bool("pair", false, "pair dedicated test number locally")
	listGroups := flag.Bool("list-groups", false, "list group names and IDs for the linked account")
	fixture := flag.Bool("fixture", false, "run synthetic message without a network connection")
	chat := flag.String("test-chat", "", "exact approved test chat JID")
	user := flag.String("test-sender", "", "exact approved test sender JID")
	allowGroup := flag.Bool("allow-group-members", false, "accept members of the exact test group")
	privateGroup := flag.String("verify-private-group", "", "require this exact approved group name before starting")
	groupSize := flag.Int("verify-group-size", 2, "require this approved number of participants in the trial group")
	guhaConfig := flag.String("guha-trial", "", "owner-scoped local allocation trial configuration")
	discover := flag.Bool("identify-test", false, "print chat and sender locally only for exact BULLION TEST IDENTIFY messages")
	enroll := flag.String("enroll", "", "save one approved test group and sender to this absolute path")
    expectedBot := flag.String("bot-number", "", "international number of the dedicated bot phone")
    policyFile := flag.String("communications", "", "absolute production communications policy path")
    flag.Parse()
    if *expectedBot != "" && !botPhone.MatchString(*expectedBot) { return fmt.Errorf("invalid bot number") }
    if *policyFile != "" && (!filepath.IsAbs(*policyFile) || *expectedBot == "") {
        return fmt.Errorf("communications policy requires an absolute path and the dedicated bot number")
    }
	if !*dedicated || !filepath.IsAbs(*stateDir) || *allowGroup || *enroll != "" || *privateGroup != "" {
		return fmt.Errorf("production needs a dedicated number and an absolute session directory")
	}
	dir = *stateDir
	guha, err := openGuha(*guhaConfig, *chat)
	if err != nil {
		return err
	}
	if guha != nil && !guha.Production {
		return fmt.Errorf("a dedicated listener requires production delivery configuration")
	}
	if *dedicated && (*discover || *chat != "" || *user != "") {
		return fmt.Errorf("dedicated mode cannot include enrollment or sender filters")
	}
	var once sync.Once
	challenge := "BULLION TEST IDENTIFY"
	if *enroll != "" {
		if !*discover || !filepath.IsAbs(*enroll) {
			return fmt.Errorf("enrollment requires identify mode and an absolute configuration path")
		}
		var token [6]byte
		if _, err = rand.Read(token[:]); err != nil {
			return err
		}
		challenge = "BULLION TEST " + hex.EncodeToString(token[:])
	}
	if !*pair && !*fixture && !*listGroups {
		fmt.Println("Ready, unpaired. Use -fixture for the offline demo.")
		return nil
	}
	if err = os.MkdirAll(dir, 0700); err != nil {
		return err
	}
	ledger := filepath.Join(dir, "shadow.db")
	if *fixture {
		_, err := process(*engine, ledger, *router, envelope{ID: "offline-01", Chat: "demo-booking", Sender: "tester", Text: "2 peti -1100 demo metals"})
		return err
	}
	ctx, cancel := signal.NotifyContext(context.Background(), os.Interrupt)
	defer cancel()
	if err = os.Chdir(dir); err != nil {
		return err
	}
	db, err := sqlstore.New(ctx, "sqlite3", "file:dedicated-device.db?_foreign_keys=on", nil)
	if err != nil {
		return err
	}
	defer db.Close()
	dev, err := db.GetFirstDevice(ctx)
	if err != nil {
		return err
	}
    if dev.ID != nil {
        if err := verifyBotPhone(*expectedBot, dev.GetJID()); err != nil { return err }
    }
    cli := whatsmeow.NewClient(dev, nil)
	defer cli.Disconnect()
	if *listGroups {
		if dev.ID == nil {
			return fmt.Errorf("link the dedicated WhatsApp number before listing groups")
		}
		if err = cli.Connect(); err != nil {
			return err
		}
		if !cli.WaitForConnection(15 * time.Second) {
			return fmt.Errorf("could not connect the linked number")
		}
		groupCtx, stop := context.WithTimeout(ctx, 15*time.Second)
		defer stop()
		groups, err := cli.GetJoinedGroups(groupCtx)
		if err != nil {
			return err
		}
		rows := make([]map[string]string, 0, len(groups))
		for _, info := range groups {
			rows = append(rows, map[string]string{"name": info.Name, "jid": info.JID.String()})
		}
		return json.NewEncoder(os.Stdout).Encode(rows)
	}
	var queue *replyQueue
	if !*discover {
		if *router == "" || (!*dedicated && (*chat == "" || (*user == "" && !*allowGroup))) {
			return fmt.Errorf("live replies need router, chat and sender")
		}
		outbox := *queuePath
		if outbox == "" {
			outbox = filepath.Join(dir, "group-replies.db")
		}
		queue, err = openQueue(*router, outbox)
		if err != nil {
			return err
		}

	}
	documents := pdfLibrary{root: filepath.Join(dir, "pdf-index"), command: filepath.Join(filepath.Dir(exe), "bullion-documents"+filepath.Ext(exe))}
	cli.AddEventHandler(func(raw interface{}) {
		m, ok := raw.(*events.Message)
		if !ok || m.SourceWebMsg != nil {
			return
		}
		txt := m.Message.GetConversation()
		ext := m.Message.GetExtendedTextMessage()
		if txt == "" {
			txt = ext.GetText()
		}
		if m.Info.IsFromMe {
			if queue != nil && *dedicated && conversation(m.Info.Chat.Server) && txt != "" {
				_, _, err := queue.remember(m.Info.Chat.String(), m.Info.Sender.String(), m.Info.ID, m.Info.Timestamp.Unix(), txt, true)
				if err != nil {
					fmt.Fprintln(os.Stderr, err)
				}
			}
			return
		}
		if *discover && m.Info.IsGroup && txt == challenge {
			if *enroll != "" {
				once.Do(func() {
					data, _ := json.Marshal(map[string]string{"chat": m.Info.Chat.String(), "sender": m.Info.Sender.String()})
					if err := os.WriteFile(*enroll+".tmp", data, 0600); err != nil {
						fmt.Fprintln(os.Stderr, err)
						cancel()
						return
					}
					if err := os.Rename(*enroll+".tmp", *enroll); err != nil {
						fmt.Fprintln(os.Stderr, err)
					}
					cancel()
				})
			} else {
				fmt.Printf("Test chat %s | test sender %s\n", m.Info.Chat.String(), m.Info.Sender.String())
			}
			return
		}
		deliveryChat := guha != nil && m.Info.IsGroup && m.Info.Chat.String() == guha.Chat
		if queue == nil || !conversation(m.Info.Chat.Server) || (!*dedicated && !deliveryChat && (!m.Info.IsGroup || m.Info.Chat.String() != *chat || (!*allowGroup && m.Info.Sender.String() != *user))) {
			return
		}
		media := false
		if txt == "" {
			switch {
			case m.Message.GetImageMessage() != nil:
				txt = m.Message.GetImageMessage().GetCaption()
			case m.Message.GetVideoMessage() != nil:
				txt = m.Message.GetVideoMessage().GetCaption()
			case m.Message.GetDocumentMessage() != nil:
				txt = m.Message.GetDocumentMessage().GetCaption()
			case m.Message.GetAudioMessage() != nil, m.Message.GetStickerMessage() != nil, m.Message.GetLocationMessage() != nil, m.Message.GetLiveLocationMessage() != nil, m.Message.GetContactMessage() != nil, m.Message.GetContactsArrayMessage() != nil, m.Message.GetPollCreationMessage() != nil, m.Message.GetPollCreationMessageV2() != nil, m.Message.GetPollCreationMessageV3() != nil:
			default:
				return
			}
			media = true
		}
		// Namespace input IDs to isolate the live shadow sample from offline fixtures.
		bookingDate := ""
		if !m.Info.Timestamp.IsZero() {
			bookingDate = m.Info.Timestamp.In(time.FixedZone("IST", 19800)).Format("2006-01-02")
		}
		chatJID := m.Info.Chat.String()
		contextInfo := ext.GetContextInfo()
		doc := m.Message.GetDocumentMessage()
		if doc != nil {
			contextInfo = doc.GetContextInfo()
		}
		mentioned := false
		for _, value := range contextInfo.GetMentionedJID() {
			jid, err := types.ParseJID(value)
			if err == nil && !jid.IsEmpty() && (jid.ToNonAD() == dev.GetJID().ToNonAD() ||
				jid.ToNonAD() == dev.GetLID().ToNonAD()) {
				mentioned = true
				break
			}
		}
		quote := contextInfo.GetStanzaID()
		forwarded := contextInfo.GetIsForwarded() || contextInfo.GetForwardingScore() > 0
		e := envelope{BotMentioned: mentioned, ChatJID: chatJID, BookingDate: bookingDate, ID: "wa-" + m.Info.ID, Chat: "demo-booking", Sender: m.Info.Sender.String(), Text: txt, Edited: m.IsEdit, Quoted: quote != "" || forwarded, Forwarded: forwarded, Media: media}
		if *router != "" {
			e.ID = "wa-" + m.Info.Chat.String() + "-" + m.Info.ID
		}
		// Keep WhatsApp send/quote routing on the original sender JID but prefer
        // the verified phone JID for registered booking permission checks.
        if *dedicated {
            phone := m.Info.Sender.ToNonAD()
            if phone.Server != "s.whatsapp.net" && m.Info.SenderAlt.Server == "s.whatsapp.net" {
                phone = m.Info.SenderAlt.ToNonAD()
            }
            if !phone.IsEmpty() {
                e.Sender = phone.String()
            }
        }
        if deliveryChat && guha.Chat != *chat && !guha.accepts(e) {
			return
		}
		e.GuhaDelivery = guha.accepts(e)
		if quote != "" && (contextInfo.GetRemoteJID() == "" || contextInfo.GetRemoteJID() == chatJID) {
			var source string
			if err := queue.call("resolve-quote", map[string]string{"chat": chatJID, "sender": m.Info.Sender.String(), "id": quote}, &source); err != nil {
				fmt.Fprintln(os.Stderr, err)
			} else {
				quote = source
			}
			e.QuotedID = "wa-" + chatJID + "-" + quote
		}
		var docErr error
        if verifyBotPhone(*expectedBot, dev.GetJID()) != nil ||
            !allowedByCommunications(*policyFile, e.ChatJID, e.Sender, e.Text) {
            return
        }
        if doc != nil && guha.accepts(e) && strings.EqualFold(filepath.Ext(doc.GetFileName()), ".pdf") {
			e.TrialPDF, docErr = guha.capture(e, doc.GetFileLength(), func(file whatsmeow.File) error {
				docCtx, stop := context.WithTimeout(ctx, 30*time.Second)
				defer stop()
				return cli.DownloadToFile(docCtx, doc, file)
			})
		} else if doc != nil && (strings.EqualFold(strings.TrimSpace(strings.SplitN(doc.GetMimetype(), ";", 2)[0]), "application/pdf") || strings.EqualFold(filepath.Ext(doc.GetFileName()), ".pdf")) {
			docCtx, stop := context.WithTimeout(ctx, 30*time.Second)
			e.Document, docErr = documents.ingest(docCtx, chatJID, e.Sender, m.Info.ID, m.Info.Timestamp.Unix(), doc.GetFileSHA256(), doc.GetFileLength(), txt, func(file whatsmeow.File) error { return cli.DownloadToFile(docCtx, doc, file) })
			stop()
			if strings.TrimSpace(e.Text) == "" {
				e.Text = "PDF attachment"
			}
		} else if !media && (quote == "" || e.QuotedID != "") {
			e.Document, docErr = documents.lookup(chatJID, e.Sender, quote, txt)
		}
		if docErr != nil {
			fmt.Fprintln(os.Stderr, "PDF context:", docErr)
			e.Document = &documentContext{Status: "unavailable"}
		}
		if *dedicated {
			stored := txt
			if media || e.Edited || e.Quoted {
				stored = ""
			}
			evidence, attach, err := queue.remember(m.Info.Chat.String(), m.Info.Sender.String(), m.Info.ID, m.Info.Timestamp.Unix(), stored, false)
			if err != nil {
				fmt.Fprintln(os.Stderr, err)
			} else if attach {
				e.Evidence = evidence
			}
		}
		if err := queue.enqueue(m.Info.Chat.String(), m.Info.Sender.String(), m.Info.ID, e, cli.GenerateMessageID(), cli.GenerateMessageID(), cli.GenerateMessageID()); err != nil {
			fmt.Fprintln(os.Stderr, err)
		}
	})
	if dev.ID == nil {
		codes, err := cli.GetQRChannel(ctx)
		if err != nil {
			return err
		}
		if err = cli.Connect(); err != nil {
			return err
		}
		for c := range codes {
			if c.Event == "code" {
				qrterminal.GenerateHalfBlock(c.Code, qrterminal.L, os.Stdout)
			} else if c.Event != "success" {
				return fmt.Errorf("pairing: %s", c.Event)
			}
		}
	} else if err = cli.Connect(); err != nil {
		return err
	}
    if err := verifyBotPhone(*expectedBot, dev.GetJID()); err != nil { return err }
    if *policyFile != "" {
        if _, err := readCommunications(*policyFile); err != nil {
            return fmt.Errorf("communications policy: %w", err)
        }
    }
    if *privateGroup != "" {
        verifyChat := *chat
		if guha != nil {
			verifyChat = guha.Chat
		}
		jid, err := types.ParseJID(verifyChat)
		if err != nil || !cli.WaitForConnection(10*time.Second) {
			return fmt.Errorf("could not verify the private trial group")
		}
		verifyCtx, stop := context.WithTimeout(ctx, 10*time.Second)
		info, err := cli.GetGroupInfo(verifyCtx, jid)
		stop()
		if err != nil || info == nil || info.Name != *privateGroup || *groupSize < 2 || len(info.Participants) != *groupSize {
			return fmt.Errorf("the configured group does not match the private trial scope")
		}
		fmt.Println("Private trial group name and participant count verified.")
	}
	if queue != nil {
		if *dedicated {
			fmt.Println("Dedicated number active. Receiving direct and group messages.")
		} else {
			fmt.Println("Restricted group trial active.")
		}
		queueChat := *chat
		if guha != nil && guha.Chat != *chat {
			queueChat = ""
		}
        processQueued := func(e envelope) (string, error) {
            if !allowedByCommunications(*policyFile, e.ChatJID, e.Sender, e.Text) {
                return "", nil
            }
			if guha.accepts(e) && !strings.HasPrefix(e.Text, "Guha review:") {
				return guha.process(ctx, e)
			}
			return process(*engine, ledger, *router, e)
		}
        sendQueued := func(item job, stage string) error {
            if !allowedReplyByCommunications(*policyFile, item.Chat, item.Body.Sender, item.Body.Text, item.Action.Text) {
                return nil
            }
			if stage == "reply" && guha.accepts(item.Body) &&
				(strings.HasPrefix(item.Action.Text, "guha-xlsx:") || strings.HasPrefix(item.Action.Text, "guha-proforma:")) {
				return guha.send(ctx, cli, item)
			}
			return sendStage(ctx, cli, item, stage)
		}
		lane := ""
		if guha != nil {
			lane = "send"
			go queue.work(ctx, guha.Chat, *user, "process", processQueued, nil)
		}
		queue.work(ctx, queueChat, *user, lane, processQueued, sendQueued)
		return nil
	}
	fmt.Println("Paired. From the test sender, send this exact text in the intended test group:", challenge)
	<-ctx.Done()
	return nil
}
func main() {
	if err := run(); err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
}

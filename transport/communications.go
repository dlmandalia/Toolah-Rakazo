package main

import (
	"encoding/json"
	"fmt"
	"io"
	"os"
	"regexp"
	"slices"
	"strings"

	"go.mau.fi/whatsmeow/types"
)

var botPhone = regexp.MustCompile("^[1-9][0-9]{7,14}$")
var groupAddress = regexp.MustCompile("^[0-9]{8,25}@g[.]us$")

type communications struct {
	Version           int      `json:"version"`
	Direct            *bool    `json:"directMessages"`
	Groups            string   `json:"groupMode"`
	AllowedGroups     []string `json:"allowedGroups"`
	BlockedGroups     []string `json:"blockedGroups"`
	AllowedSenders    []string `json:"allowedSenders"`
	BlockedSenders    []string `json:"blockedSenders"`
	BlockedTerms      []string `json:"blockedTerms"`
	BlockedReplyTerms []string `json:"blockedReplyTerms"`
	BookingOperators  []string `json:"bookingOperators"`
	Delivery          *struct {
		Chat      string   `json:"chat"`
		Operators []string `json:"operators"`
	} `json:"delivery"`
}

func readCommunications(path string) (communications, error) {
	var rules communications
	f, err := os.Open(path)
	if err != nil {
		return rules, err
	}
	defer f.Close()
	data, err := io.ReadAll(io.LimitReader(f, 65537))
	if err != nil {
		return rules, err
	}
	if len(data) > 65536 {
		return rules, fmt.Errorf("communications policy exceeds 64 KiB")
	}
	if !json.Valid(data) {
		return rules, fmt.Errorf("invalid communications JSON")
	}
	d := json.NewDecoder(strings.NewReader(string(data)))
	d.DisallowUnknownFields()
	if err := d.Decode(&rules); err != nil {
		return rules, err
	}
	if rules.Version != 1 || rules.Direct == nil || !slices.Contains([]string{"all", "allowlist", "off"}, rules.Groups) {
		return rules, fmt.Errorf("invalid communications version, directMessages or groupMode")
	}
	for _, list := range [][]string{rules.AllowedGroups, rules.BlockedGroups} {
		for _, s := range list {
			if !groupAddress.MatchString(s) {
				return rules, fmt.Errorf("invalid group JID")
			}
		}
	}
	for _, list := range [][]string{rules.AllowedSenders, rules.BlockedSenders} {
		for _, s := range list {
			if !botPhone.MatchString(s) {
				return rules, fmt.Errorf("invalid sender phone number")
			}
		}
	}
	for _, term := range slices.Concat(rules.BlockedTerms, rules.BlockedReplyTerms) {
		if strings.TrimSpace(term) == "" || len(term) > 200 {
			return rules, fmt.Errorf("invalid blocked term")
		}
	}
	return rules, nil
}

func (r communications) permits(chat, sender, content string) bool {
	address, err := types.ParseJID(chat)
	if err != nil || !conversation(address.Server) {
		return false
	}
	if address.Server == types.GroupServer {
		if r.Groups == "off" || slices.Contains(r.BlockedGroups, chat) ||
			(r.Groups == "allowlist" && !slices.Contains(r.AllowedGroups, chat)) {
			return false
		}
	} else if !*r.Direct {
		return false
	}
	jid, err := types.ParseJID(sender)
	if err != nil {
		return false
	}
	verifiedPhone := jid.Server == types.DefaultUserServer
	if len(r.AllowedSenders) > 0 && (!verifiedPhone || !slices.Contains(r.AllowedSenders, jid.User)) {
		return false
	}
	if len(r.BlockedSenders) > 0 && (!verifiedPhone || slices.Contains(r.BlockedSenders, jid.User)) {
		// Without a verified phone mapping the sender cannot be checked against the blocklist.
		return false
	}
	content = strings.ToLower(content)
	for _, term := range r.BlockedTerms {
		if strings.Contains(content, strings.ToLower(strings.TrimSpace(term))) {
			return false
		}
	}
	return true
}

func allowedByCommunications(path, chat, sender, content string) bool {
	if path == "" {
		return true
	}
	rules, err := readCommunications(path)
	return err == nil && rules.permits(chat, sender, content)
}

func verifyBotPhone(expected string, actual types.JID) error {
	if expected == "" {
		return nil
	}
	if actual.Server != types.DefaultUserServer || actual.User != expected {
		return fmt.Errorf("the linked WhatsApp account does not match botNumber in server.json; use the intended bot phone or a separate installation root")
	}
	return nil
}

func allowedReplyByCommunications(path, chat, sender, inbound, reply string) bool {
	if path == "" {
		return true
	}
	rules, err := readCommunications(path)
	if err != nil || !rules.permits(chat, sender, inbound) {
		return false
	}
	reply = strings.ToLower(reply)
	for _, term := range rules.BlockedReplyTerms {
		if strings.Contains(reply, strings.ToLower(strings.TrimSpace(term))) {
			return false
		}
	}
	return true
}

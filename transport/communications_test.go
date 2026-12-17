package main

import (
	"os"
	"path/filepath"
	"testing"

	"go.mau.fi/whatsmeow/types"
)

func TestCommunicationsReloadsAndDeniesBeforeRouting(t *testing.T) {
	const group = "123456780000@g.us"
	const phone = "919000000001@s.whatsapp.net"
	f := filepath.Join(t.TempDir(), "policy.json")
	write := func(s string) {
		t.Helper()
		if err := os.WriteFile(f, []byte(s), 0600); err != nil {
			t.Fatal(err)
		}
	}
	write(`{"version":1,"directMessages":false,"groupMode":"allowlist","allowedGroups":["123456780000@g.us"],"blockedSenders":["919000000002"],"blockedTerms":["Unwanted"],"blockedReplyTerms":["example leak"]}`)
	table := []struct {
		chat, sender, body string
		want               bool
	}{
		{group, phone, "Please book 1 peti", true},
		{group, phone, "UNWANTED offer", false},
		{group, "919000000002@s.whatsapp.net", "Hi", false},
		{group, "222222222@lid", "Unmapped sender", false},
		{phone, phone, "Direct", false},
		{"123456789999@g.us", phone, "Other group", false},
	}
	for _, c := range table {
		if got := allowedByCommunications(f, c.chat, c.sender, c.body); got != c.want {
			t.Errorf("%+v: got %v", c, got)
		}
	}
	if allowedReplyByCommunications(f, group, phone, "valid", "An EXAMPLE LEAK is blocked") ||
		!allowedReplyByCommunications(f, group, phone, "valid", "confirmed") {
		t.Fatal("outbound rule did not match")
	}
	write(`{"version":1,"directMessages":true,"groupMode":"all","blockedGroups":["123456780000@g.us"]}`)
	if allowedByCommunications(f, group, phone, "now blocked") || !allowedByCommunications(f, phone, phone, "now allowed") {
		t.Fatal("updated rules did not apply")
	}
	write(`{"version":1,"directMessages":true,"groupMode":"all","typo":true}`)
	if allowedByCommunications(f, phone, phone, "invalid file") {
		t.Fatal("invalid policy allowed intake")
	}
}

func TestPairedPhoneMustMatchConfiguredBot(t *testing.T) {
	actual := types.NewJID("919000000001", types.DefaultUserServer)
	if verifyBotPhone("919000000001", actual) != nil || verifyBotPhone("919000000002", actual) == nil {
		t.Fatal("bot identity was not verified")
	}
}

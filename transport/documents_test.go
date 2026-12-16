package main

import (
	"bytes"
	"context"
	"crypto/sha256"
	"fmt"
	"go.mau.fi/whatsmeow"
	"path/filepath"
	"strings"
	"testing"
)

// Construct a two-page PDF with a real cross-reference table to exercise the
// installed extractor as well as persistence and page attribution.
func fixturePDF(contents ...string) []byte {
	var buf bytes.Buffer
	fmt.Fprint(&buf, "%PDF-1.4\n")
	offsets := []int{0}
	object := func(body string) {
		n := len(offsets)
		offsets = append(offsets, buf.Len())
		fmt.Fprintf(&buf, "%d 0 obj\n%s\nendobj\n", n, body)
	}
	object("<< /Type /Catalog /Pages 2 0 R >>")
	var kids []string
	for i := range contents {
		kids = append(kids, fmt.Sprintf("%d 0 R", 4+2*i))
	}
	object(fmt.Sprintf("<< /Type /Pages /Count %d /Kids [%s] >>", len(contents), strings.Join(kids, " ")))
	object("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>")
	for i, text := range contents {
		object(fmt.Sprintf("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 800] /Resources << /Font << /F1 3 0 R >> >> /Contents %d 0 R >>", 5+2*i))
		stream := "BT /F1 12 Tf 30 700 Td (" + text + ") Tj ET"
		object(fmt.Sprintf("<< /Length %d >>\nstream\n%s\nendstream", len(stream), stream))
	}
	start := buf.Len()
	fmt.Fprintf(&buf, "xref\n0 %d\n0000000000 65535 f \n", len(offsets))
	for _, off := range offsets[1:] {
		fmt.Fprintf(&buf, "%010d 00000 n \n", off)
	}
	fmt.Fprintf(&buf, "trailer\n<< /Size %d /Root 1 0 R >>\nstartxref\n%d\n%%%%EOF\n", len(offsets), start)
	return buf.Bytes()
}

func TestPDFIngestionAndScopedRetrieval(t *testing.T) {
	router := testRouter(t)
	lib := pdfLibrary{root: t.TempDir(), command: filepath.Join(filepath.Dir(router), "bullion-documents"+filepath.Ext(router))}
	body := fixturePDF("Silver batch A", "Settlement payable 4200")
	h := sha256.Sum256(body)
	reads := 0
	download := func(file whatsmeow.File) error { reads++; _, err := file.Write(body); return err }
	for _, id := range []string{"m1", "m2"} {
		got, err := lib.ingest(context.Background(), "group", "alice", id, 10, h[:], uint64(len(body)), "", download)
		if err != nil || got.Status != "indexed" {
			t.Fatalf("extract: %#v %v", got, err)
		}
	}
	if reads != 1 {
		t.Fatalf("downloaded %d times", reads)
	}
	reopened := pdfLibrary{root: lib.root, command: lib.command}
	for _, quote := range []string{"m1", "m2", ""} {
		got, err := reopened.lookup("group", "alice", quote, "Settlement in pdf?")
		if err != nil || got.Status != "matched" || len(got.Pages) != 1 || got.Pages[0].Page != 2 || !strings.Contains(got.Pages[0].Text, "4200") {
			t.Fatalf("retrieval: %#v %v", got, err)
		}
	}
	for _, s := range [][2]string{{"group", "bob"}, {"other", "alice"}} {
		got, err := lib.lookup(s[0], s[1], "m1", "pdf settlement?")
		if err != nil || len(got.Pages) != 0 {
			t.Fatalf("cross-scope read: %#v %v", got, err)
		}
	}
	got, err := lib.lookup("group", "alice", "unknown", "pdf settlement")
	if err != nil || len(got.Pages) != 0 {
		t.Fatalf("unknown quote retrieved latest: %#v %v", got, err)
	}
	got, err = lib.lookup("group", "alice", "", "sell 3 peti")
	if err != nil || got != nil {
		t.Fatalf("unsolicited document %#v %v", got, err)
	}
	blank := fixturePDF("")
	b := sha256.Sum256(blank)
	got, err = lib.ingest(context.Background(), "group", "alice", "scan", 20, b[:], uint64(len(blank)), "", func(file whatsmeow.File) error { _, err := file.Write(blank); return err })
	if err != nil || got.Status != "unreadable" {
		t.Fatalf("blank: %#v %v", got, err)
	}
	got, err = lib.lookup("group", "alice", "", "pdf settlement")
	if err != nil || got.Status != "unreadable" || len(got.Pages) != 0 {
		t.Fatalf("stale read after scan: %#v %v", got, err)
	}
}

package main

import (
	"bytes"
	"context"
	"encoding/hex"
	"encoding/json"
	"errors"
	"io"
	"os"
	"os/exec"
	"path/filepath"
	"time"

	"go.mau.fi/whatsmeow"
)

const maxPDFBytes = 16 << 20

// WhatsApp stores encrypted media with padding and a MAC. Bound the streamed
// bytes independently of the sender's declared plaintext length.
type boundedPDFFile struct{ whatsmeow.File }

func (f boundedPDFFile) Write(b []byte) (int, error) {
	pos, err := f.Seek(0, io.SeekCurrent)
	if err != nil {
		return 0, err
	}
	if pos+int64(len(b)) > maxPDFBytes+64 {
		return 0, errors.New("PDF exceeds download limit")
	}
	return f.File.Write(b)
}

type documentPage struct {
	Page int    `json:"page"`
	Text string `json:"text"`
}
type documentContext struct {
	Status string         `json:"status"`
	Pages  []documentPage `json:"pages,omitempty"`
}
type pdfLibrary struct{ root, command string }
type documentRequest struct {
	Chat   string `json:"chat"`
	Sender string `json:"sender"`
	ID     string `json:"id,omitempty"`
	At     int64  `json:"at,omitempty"`
	Hash   string `json:"hash,omitempty"`
	Size   uint64 `json:"size,omitempty"`
	Query  string `json:"query,omitempty"`
	Quote  string `json:"quote,omitempty"`
	Path   string `json:"path,omitempty"`
}
type documentResult struct {
	documentContext
	Download bool `json:"download"`
}

func (l *pdfLibrary) call(ctx context.Context, op string, r documentRequest) (*documentResult, error) {
	data, err := json.Marshal(r)
	if err != nil {
		return nil, err
	}
	cmd := exec.CommandContext(ctx, l.command, l.root, op)
	cmd.Stdin = bytes.NewReader(data)
	cmd.Stderr = os.Stderr
	out, err := cmd.Output()
	if err != nil {
		return nil, err
	}
	var result *documentResult
	err = json.Unmarshal(out, &result)
	return result, err
}
func (l *pdfLibrary) lookup(chat, sender, quote, query string) (*documentContext, error) {
	ctx, stop := context.WithTimeout(context.Background(), 8*time.Second)
	defer stop()
	r, err := l.call(ctx, "lookup", documentRequest{Chat: chat, Sender: sender, Quote: quote, Query: query})
	if err != nil || r == nil {
		return nil, err
	}
	return &r.documentContext, nil
}
func (l *pdfLibrary) ingest(ctx context.Context, chat, sender, id string, at int64, hash []byte, size uint64, query string, download func(whatsmeow.File) error) (*documentContext, error) {
	req := documentRequest{Chat: chat, Sender: sender, ID: id, At: at, Hash: hex.EncodeToString(hash), Size: size, Query: query}
	r, err := l.call(ctx, "begin", req)
	if err != nil {
		return nil, err
	}
	if r == nil {
		return nil, errors.New("missing PDF handshake")
	}
	if !r.Download {
		return &r.documentContext, nil
	}
	if size == 0 || size > maxPDFBytes {
		return nil, errors.New("invalid PDF download size")
	}
	f, err := os.CreateTemp("", "bullion-media-*.pdf")
	if err != nil {
		return nil, err
	}
	defer os.Remove(f.Name())
	err = download(boundedPDFFile{f})
	closeErr := f.Close()
	if err != nil {
		return nil, err
	}
	if closeErr != nil {
		return nil, closeErr
	}
	req.Path = filepath.Clean(f.Name())
	r, err = l.call(ctx, "complete", req)
	if err != nil {
		return nil, err
	}
	if r == nil || r.Download {
		return nil, errors.New("incomplete PDF ingestion")
	}
	return &r.documentContext, nil
}

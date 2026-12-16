package main

import (
	"bytes"
	"context"
	"encoding/json"
	"fmt"
	"os"
	"os/exec"
	"time"

	"go.mau.fi/whatsmeow"
	"go.mau.fi/whatsmeow/proto/waE2E"
	"go.mau.fi/whatsmeow/types"
	"google.golang.org/protobuf/proto"
)

// Rust owns the durable outbox and selects each action. Go hands the prepared
// action to whatsmeow and reports success using the original stable message ID.
type replyQueue struct {
	router, path string
	signal       chan struct{}
	delivery     chan struct{}
}
type action struct {
	Kind      string `json:"kind"`
	Text      string `json:"text"`
	MessageID string `json:"message_id"`
	Platform  string `json:"platform"`
}
type job struct {
	Chat     string   `json:"chat"`
	Sender   string   `json:"sender"`
	ID       string   `json:"id"`
	Body     envelope `json:"body"`
	Stage    string   `json:"stage"`
	Decision string   `json:"decision"`
	Action   action   `json:"action"`
}

func openQueue(router, path string) (*replyQueue, error) {
	q := &replyQueue{router: router, path: path, signal: make(chan struct{}, 1), delivery: make(chan struct{}, 1)}
	return q, q.call("init", nil, nil)
}
func (q *replyQueue) call(op string, input, reply interface{}) error {
	b, err := json.Marshal(input)
	if err != nil {
		return err
	}
	ctx, cancel := context.WithTimeout(context.Background(), 20*time.Second)
	defer cancel()
	cmd := exec.CommandContext(ctx, q.router, "--queue", q.path, op)
	cmd.Stdin = bytes.NewReader(b)
	cmd.Stderr = os.Stderr
	result, err := cmd.Output()
	if err != nil {
		return fmt.Errorf("reply queue %s: %w", op, err)
	}
	if reply != nil {
		return json.Unmarshal(result, reply)
	}
	return nil
}
func (q *replyQueue) enqueue(chat, sender, id string, e envelope, ack, reaction, reply string) error {
	err := q.call("enqueue", map[string]interface{}{"chat": chat, "sender": sender, "id": id, "body": e, "ack_id": ack, "reaction_id": reaction, "reply_id": reply}, nil)
	if e.GuhaDelivery {
		wake(q.delivery)
	}
	wake(q.signal)
	return err
}
func wake(signal chan struct{}) {
	select {
	case signal <- struct{}{}:
	default:
	}
}
func (q *replyQueue) step(chat, sender string, process func(envelope) (string, error), send func(job, string) error) (bool, error) {
	return q.stepLane(chat, sender, "", process, send)
}
func (q *replyQueue) stepLane(chat, sender, lane string, process func(envelope) (string, error), send func(job, string) error) (bool, error) {
	var j *job
	if err := q.call("next", map[string]string{"chat": chat, "sender": sender, "delivery_lane": lane}, &j); err != nil {
		return false, err
	}
	if j == nil {
		return false, nil
	}
	var err error
	switch j.Action.Kind {
	case "waiting":
		return false, nil
	case "finished":
	case "process":
		j.Decision, err = process(j.Body)
	default:
		err = send(*j, j.Action.Kind)
	}
	result := map[string]interface{}{"chat": j.Chat, "sender": j.Sender, "id": j.ID, "stage": j.Stage, "decision": j.Decision, "platform": j.Action.Platform, "failed": err != nil}
	if j.Action.Platform == "" {
		delete(result, "platform")
	}
	if commitErr := q.call("complete", result, nil); commitErr != nil {
		return true, commitErr
	}
	if lane == "process" {
		wake(q.signal)
	}
	return true, err
}
func (q *replyQueue) work(ctx context.Context, chat, sender, lane string, process func(envelope) (string, error), send func(job, string) error) {
	signal := q.signal
	if lane == "process" {
		signal = q.delivery
	}
	ticker := time.NewTicker(time.Second)
	defer ticker.Stop()
	for ctx.Err() == nil {
		worked, err := q.stepLane(chat, sender, lane, process, send)
		if err != nil {
			fmt.Println("Group reply pending:", err)
		}
		if worked {
			continue
		}
		select {
		case <-ctx.Done():
			return
		case <-signal:
		case <-ticker.C:
		}
	}
}
func sendStage(ctx context.Context, cli *whatsmeow.Client, j job, stage string) error {
	chat, err := types.ParseJID(j.Chat)
	if err != nil {
		return err
	}
	sender, err := types.ParseJID(j.Sender)
	if err != nil {
		return err
	}
	var message *waE2E.Message
	if stage == "reply" {
		message = &waE2E.Message{ExtendedTextMessage: &waE2E.ExtendedTextMessage{Text: proto.String(j.Action.Text), ContextInfo: &waE2E.ContextInfo{StanzaID: proto.String(j.ID), Participant: proto.String(j.Sender), QuotedMessage: &waE2E.Message{Conversation: proto.String(j.Body.Text)}}}}
	} else {
		message = cli.BuildReaction(chat, sender, j.ID, j.Action.Text)
	}
	sendCtx, cancel := context.WithTimeout(ctx, 25*time.Second)
	defer cancel()
	_, err = cli.SendMessage(sendCtx, chat, message, whatsmeow.SendRequestExtra{ID: j.Action.MessageID})
	return err
}

type turn struct {
	Text    string `json:"text"`
	Sender  string `json:"sender"`
	Thread  string `json:"thread"`
	At      int64  `json:"at"`
	Trusted bool   `json:"trusted_reply"`
}
type evidence struct {
	Thread  string `json:"thread"`
	At      int64  `json:"at"`
	History []turn `json:"history"`
}

func (q *replyQueue) remember(chat, sender, id string, at int64, text string, trusted bool) (*evidence, bool, error) {
	var out struct {
		evidence
		Attach bool `json:"attach"`
	}
	err := q.call("remember", map[string]interface{}{"chat": chat, "sender": sender, "id": id, "at": at, "text": text, "trusted": trusted}, &out)
	return &out.evidence, out.Attach, err
}

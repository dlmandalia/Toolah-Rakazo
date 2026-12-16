package main

import (
	"database/sql"
	"errors"
	"os"
	"path/filepath"
	"reflect"
	"testing"
)

func TestGroupQueue(t *testing.T) {
	for _, decision := range []string{"booked", "review", "ignored"} {
		t.Run(decision, func(t *testing.T) {
			t.Parallel()
			path := filepath.Join(t.TempDir(), "q.db")
			q, err := openQueue(testRouter(t), path)
			if err != nil {
				t.Fatal(err)
			}
			e := envelope{ID: "one", Text: "synthetic"}
			if err = q.enqueue("g", "s", "one", e, "a", "b", "c"); err != nil {
				t.Fatal(err)
			}
			calls := []string{}
			process := func(envelope) (string, error) { return decision, nil }
			send := func(j job, s string) error { calls = append(calls, s); return nil }
			if ran, _ := q.step("other", "s", process, send); ran {
				t.Fatal("cross-group reply")
			}
			if _, err = q.step("g", "s", process, send); err != nil {
				t.Fatal(err)
			}

			q, err = openQueue(testRouter(t), path)
			if err != nil {
				t.Fatal(err)
			}

			q.enqueue("g", "s", "one", e, "d", "e", "f")
			if _, err = q.step("g", "s", func(envelope) (string, error) { return "pending", errors.New("offline") }, send); err == nil {
				t.Fatal("missing failure")
			}
			if ran, err := q.step("g", "s", process, send); err != nil || ran {
				t.Fatalf("retry should wait for its durable deadline: ran=%v err=%v", ran, err)
			}
			db, err := sql.Open("sqlite3", path)
			if err != nil {
				t.Fatal(err)
			}
			if _, err = db.Exec("UPDATE replies SET due=0"); err != nil {
				t.Fatal(err)
			}
			db.Close()
			for i := 0; i < 5; i++ {
				ran, err := q.step("g", "s", process, send)
				if err != nil {
					t.Fatal(err)
				}
				if !ran {
					break
				}
			}
			want := []string{"ack", "reaction", "reply"}
			if decision == "ignored" {
				want = want[:2]
			}
			if !reflect.DeepEqual(calls, want) {
				t.Fatal(calls)
			}
		})
	}
}

func TestDedicatedNumberRoutes(t *testing.T) {
	q, err := openQueue(testRouter(t), filepath.Join(t.TempDir(), "inbox.db"))
	if err != nil {
		t.Fatal(err)
	}

	targets := []string{"alice@s.whatsapp.net", "team@g.us"}
	for _, target := range targets {
		if err := q.enqueue(target, "user", "same-id", envelope{Text: "test"}, "ack", "reaction", "reply"); err != nil {
			t.Fatal(err)
		}
	}
	var replies []string
	for i := 0; i < 9; i++ {
		ran, err := q.step("", "", func(envelope) (string, error) { return "review", nil }, func(j job, stage string) error {
			if stage == "reply" {
				replies = append(replies, j.Chat)
			}
			return nil
		})
		if err != nil {
			t.Fatal(err)
		}
		if !ran {
			break
		}
	}
	if !reflect.DeepEqual(replies, targets) {
		t.Fatal(replies)
	}
	if !conversation("lid") || !conversation("s.whatsapp.net") || !conversation("g.us") || conversation("broadcast") || conversation("newsletter") {
		t.Fatal("incorrect conversation scope")
	}
}

func TestTrustedContextIsolation(t *testing.T) {
	q, err := openQueue(testRouter(t), filepath.Join(t.TempDir(), "context.db"))
	if err != nil {
		t.Fatal(err)
	}

	for _, r := range []struct {
		chat, id string
		trusted  bool
	}{{"a", "1", false}, {"b", "2", true}, {"a", "3", true}} {
		if _, _, err = q.remember(r.chat, "sender", r.id, 100, r.id, r.trusted); err != nil {
			t.Fatal(err)
		}
	}
	e, _, err := q.remember("a", "user", "4", 101, "1", false)
	if err != nil || len(e.History) != 2 || e.History[0].Text != "1" || e.History[0].Trusted || e.History[1].Text != "3" || !e.History[1].Trusted {
		t.Fatalf("incorrect prior turns: %+v %v", e, err)
	}
}

func testRouter(t *testing.T) string {
	t.Helper()
	if exe := os.Getenv("BULLION_ROUTER"); exe != "" {
		return exe
	}
	for _, name := range []string{"bullion-router", "bullion-router.exe"} {
		path, err := filepath.Abs(filepath.Join("..", "engine", "target", "debug", name))
		if err == nil {
			if _, err = os.Stat(path); err == nil {
				return path
			}
		}
	}
	t.Fatal("build bullion-router or set BULLION_ROUTER before running bridge integration tests")
	return ""
}

package agent

import (
	"context"
	"io"
	"log"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync/atomic"
	"testing"
	"testing/synctest"
	"time"

	"github.com/coder/websocket"

	"orquester/box-agent/internal/wire"
)

// daemonServer serves an HTTP handler as the daemon of an agent that never ran.
func daemonServer(t *testing.T, handler func(a *Agent, w http.ResponseWriter, r *http.Request)) *Agent {
	t.Helper()
	a := &Agent{
		log:        log.New(io.Discard, "", 0),
		procs:      newProcRegistry(),
		linkUp:     make(chan struct{}),
		stop:       make(chan struct{}),
		boxID:      "box-test",
		credential: "test",
	}
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) { handler(a, w, r) }))
	t.Cleanup(srv.Close)
	a.cfg = Config{DaemonURL: srv.URL, DataDir: t.TempDir()}
	a.client = daemonClient(a.cfg)
	return a
}

func waitFor(t *testing.T, what string, done <-chan struct{}) {
	t.Helper()
	select {
	case <-done:
	case <-time.After(20 * time.Second):
		t.Fatalf("timed out waiting for %s", what)
	}
}

func TestSilentDaemonIsNoticedWhileOutputIsStuck(t *testing.T) {
	ended := make(chan struct{})
	a := daemonServer(t, func(a *Agent, w http.ResponseWriter, r *http.Request) {
		conn, err := websocket.Accept(w, r, nil)
		if err != nil {
			return
		}
		link := newLink(a, conn, wire.AgentConfig{HeartbeatMs: 100})
		go func() {
			// Fills the socket's buffers, then blocks: the peer reads nothing.
			for chunk := make([]byte, wire.MaxFramePayload); link.sendData(2, wire.StreamFromBox, chunk) == nil; {
			}
		}()
		link.serve()
		close(ended)
	})
	conn, _, err := websocket.Dial(t.Context(), "ws"+strings.TrimPrefix(a.cfg.DaemonURL, "http"), nil)
	if err != nil {
		t.Fatal(err)
	}
	defer conn.CloseNow()
	waitFor(t, "the link to drop", ended)
}

func TestStopWhileTheWelcomeIsHandledClosesTheLink(t *testing.T) {
	a := daemonServer(t, func(a *Agent, w http.ResponseWriter, r *http.Request) {
		conn, err := websocket.Accept(w, r, nil)
		if err != nil {
			return
		}
		defer conn.CloseNow()
		if _, _, err := conn.Read(r.Context()); err != nil {
			return
		}
		// The stop finds no link: the agent has none before it handled the welcome.
		a.stopWith(0, false)
		_ = conn.Write(r.Context(), websocket.MessageText, []byte(`{"t":"welcome","boxId":"box-test","config":{"heartbeatMs":60000,"forwards":[]}}`))
		_, _, _ = conn.Read(r.Context())
	})
	ended := make(chan struct{})
	go func() {
		defer close(ended)
		if welcomed, err := a.connectOnce(t.Context()); !welcomed {
			t.Errorf("connectOnce: %v", err)
		}
	}()
	waitFor(t, "the link to close", ended)
}

func TestARejectAfterTheWelcomeKeepsTheBackoff(t *testing.T) {
	a := daemonServer(t, func(_ *Agent, w http.ResponseWriter, r *http.Request) {
		conn, err := websocket.Accept(w, r, nil)
		if err != nil {
			return
		}
		defer conn.CloseNow()
		if _, _, err := conn.Read(r.Context()); err != nil {
			return
		}
		for _, frame := range []string{
			`{"t":"welcome","boxId":"box-test","config":{"heartbeatMs":60000,"forwards":[]}}`,
			`{"t":"reject","code":"AGENT_OUTDATED","message":"could not update"}`,
		} {
			_ = conn.Write(r.Context(), websocket.MessageText, []byte(frame))
		}
		_, _, _ = conn.Read(r.Context())
	})
	welcomed, err := a.connectOnce(t.Context())
	if welcomed || err == nil || !strings.Contains(err.Error(), "AGENT_OUTDATED") {
		t.Fatalf("connectOnce = %v, %v; want the daemon's refusal", welcomed, err)
	}
}

func TestOneUpdateDownloadRunsAtATime(t *testing.T) {
	var hits atomic.Int32
	started, release := make(chan struct{}), make(chan struct{})
	a := daemonServer(t, func(_ *Agent, w http.ResponseWriter, _ *http.Request) {
		if hits.Add(1) == 1 {
			close(started)
			<-release
		}
		w.WriteHeader(http.StatusServiceUnavailable)
	})
	first := make(chan struct{})
	go func() {
		defer close(first)
		_ = a.selfUpdate(t.Context(), "/agent", "")
	}()
	waitFor(t, "the first download", started)
	ctx, cancel := context.WithTimeout(t.Context(), 200*time.Millisecond)
	defer cancel()
	_ = a.selfUpdate(ctx, "/agent", "")
	during := hits.Load()
	close(release)
	waitFor(t, "the first download to fail", first)
	if during != 1 {
		t.Fatalf("%d downloads ran at once", during)
	}
	// A failed update makes room for the next.
	_ = a.selfUpdate(t.Context(), "/agent", "")
	if hits.Load() != 2 {
		t.Fatalf("downloads = %d; want a second one after the first failed", hits.Load())
	}
}

type roundTrip func(*http.Request) (*http.Response, error)

func (f roundTrip) RoundTrip(r *http.Request) (*http.Response, error) { return f(r) }

func TestRejectsDuringAnUpdateDoNotQueueMoreUpdates(t *testing.T) {
	synctest.Test(t, func(t *testing.T) {
		var downloads atomic.Int32
		release := make(chan struct{})
		a := &Agent{log: log.New(io.Discard, "", 0), procs: newProcRegistry(), stop: make(chan struct{}), credential: "test"}
		a.client = &http.Client{Transport: roundTrip(func(*http.Request) (*http.Response, error) {
			downloads.Add(1)
			<-release
			return &http.Response{StatusCode: http.StatusServiceUnavailable, Body: http.NoBody}, nil
		})}
		reject := &wire.Reject{Code: "AGENT_OUTDATED", UpgradeURL: "http://daemon/agent"}
		for range 3 {
			a.handleReject(reject)
		}
		synctest.Wait()
		close(release)
		synctest.Wait()
		if got := downloads.Load(); got != 1 {
			t.Fatalf("three rejects during one update started %d downloads", got)
		}
		a.handleReject(reject)
		synctest.Wait()
		if got := downloads.Load(); got != 2 {
			t.Fatalf("downloads = %d; want another one for a reject after the update failed", got)
		}
	})
}

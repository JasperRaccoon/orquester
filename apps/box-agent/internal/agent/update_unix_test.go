//go:build !windows

package agent

import (
	"crypto/sha256"
	"encoding/hex"
	"net/http"
	"net/http/httptest"
	"os"
	"testing"
	"time"

	"orquester/box-agent/internal/wire"
)

func TestADeferredUpdateWaitsForAProcessStartedDuringTheDownload(t *testing.T) {
	// The build is this test's own executable: installing it leaves the file as it was.
	exe, err := executablePath()
	if err != nil {
		t.Fatal(err)
	}
	build, err := os.ReadFile(exe)
	if err != nil {
		t.Fatal(err)
	}
	downloading, finish := make(chan struct{}, 2), make(chan struct{})
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		downloading <- struct{}{}
		<-finish
		_, _ = w.Write(build)
	}))
	t.Cleanup(srv.Close)
	d := newTestDaemon(t, func(a *Agent) {
		a.cfg.DaemonURL = srv.URL
		a.client = srv.Client()
		a.credential = "test-credential"
	})
	sum := sha256.Sum256(build)
	update := &wire.UpdateParams{URL: "/build", SHA256: hex.EncodeToString(sum[:])}
	d.send(map[string]any{"t": "req", "id": 1, "method": "agent.update", "params": update})
	// startDuring starts a process while the build downloads, then lets the update end without installing it.
	startDuring := func(ch int, procID string) {
		<-downloading
		d.agent.updateMu.Lock()
		update := d.agent.updating
		d.agent.updateMu.Unlock()
		d.openExec(ch, map[string]any{"command": "sleep 1000", "shell": true, "detach": map[string]any{"procId": procID}})
		finish <- struct{}{}
		select {
		case <-update:
		case <-d.agent.stop:
			t.Fatal("the update restarted orq-agent over a running process")
		}
	}
	kill := func(procID string) {
		d.send(map[string]any{"t": "req", "id": 2, "method": "proc.signal", "params": map[string]any{"procId": procID, "signal": "SIGKILL"}})
	}
	startDuring(1, "late")
	res := d.expect("the answer to agent.update", func(msg map[string]any) bool { return msg["t"] == "res" && msg["id"] == float64(1) })
	if failure, _ := res["error"].(map[string]any); failure["code"] != "BUSY" {
		t.Fatalf("an update over a process that started meanwhile: %v; want BUSY", res)
	}
	// The deferred update waits for a process that starts during its own download too.
	kill("late")
	startDuring(3, "later")
	kill("later")
	select {
	case <-downloading:
	case <-time.After(10 * time.Second):
		t.Fatal("the update was not tried again once the process ended")
	}
	finish <- struct{}{}
	select {
	case <-d.agent.stop:
	case <-time.After(10 * time.Second):
		t.Fatal("the update was not applied once the process ended")
	}
}

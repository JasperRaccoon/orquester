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
	result := make(chan error, 1)
	go func() { result <- d.agent.selfUpdate(t.Context(), update.URL, update.SHA256) }()
	<-downloading
	d.openExec(1, map[string]any{"command": "sleep 1000", "shell": true, "detach": map[string]any{"procId": "late"}})
	close(finish)
	err = <-result
	if err == nil || d.agent.stopped() {
		t.Fatalf("the update restarted orq-agent over a running process (err = %v)", err)
	}
	d.agent.updateFailed(update, err)

	d.send(map[string]any{"t": "req", "id": 2, "method": "proc.signal", "params": map[string]any{"procId": "late", "signal": "SIGKILL"}})
	select {
	case <-d.agent.stop:
	case <-time.After(10 * time.Second):
		t.Fatal("the update was not applied once the process ended")
	}
}

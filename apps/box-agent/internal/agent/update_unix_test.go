//go:build !windows

package agent

import (
	"crypto/sha256"
	"encoding/hex"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"testing"
	"time"

	"orquester/box-agent/internal/wire"
)

// ownBuild is this test's own executable: installing it leaves the file as it was.
func ownBuild(t *testing.T) []byte {
	t.Helper()
	exe, err := executablePath()
	if err != nil {
		t.Fatal(err)
	}
	build, err := os.ReadFile(exe)
	if err != nil {
		t.Fatal(err)
	}
	return build
}

func TestADeferredUpdateWaitsForAProcessStartedDuringTheDownload(t *testing.T) {
	build := ownBuild(t)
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

func TestAnUpdateDeferredAfterTheLastProcessEndedIsApplied(t *testing.T) {
	build := ownBuild(t)
	downloading, finish := make(chan struct{}, 2), make(chan struct{})
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		_, _ = w.Write(build[:1])
		w.(http.Flusher).Flush()
		downloading <- struct{}{}
		<-finish
		_, _ = w.Write(build[1:])
	}))
	t.Cleanup(srv.Close)
	d := newTestDaemon(t, func(a *Agent) {
		a.cfg.DaemonURL = srv.URL
		a.client = srv.Client()
		a.credential = "test-credential"
	})
	exe, err := executablePath()
	if err != nil {
		t.Fatal(err)
	}
	answer := func(id float64) map[string]any {
		return d.expect("an answer", func(msg map[string]any) bool { return msg["t"] == "res" && msg["id"] == id })
	}
	d.send(map[string]any{"t": "req", "id": 1, "method": "fs.watch", "params": map[string]any{"watchId": "w", "path": filepath.Dir(exe)}})
	answer(1)
	// The staged build next to the executable: `change` is what happened to it.
	staged := func(change string) {
		d.expect("the staged build's "+change, func(msg map[string]any) bool {
			data, _ := msg["data"].(map[string]any)
			changes, _ := data["changes"].([]any)
			return slices.ContainsFunc(changes, func(entry any) bool {
				found, _ := entry.(map[string]any)
				path, _ := found["path"].(string)
				return found["type"] == change && strings.Contains(path, ".update-")
			})
		})
	}
	sum := sha256.Sum256(build)
	update := &wire.UpdateParams{URL: "/build", SHA256: hex.EncodeToString(sum[:])}
	d.send(map[string]any{"t": "req", "id": 2, "method": "agent.update", "params": update})
	<-downloading
	staged("create")
	procs := d.agent.procs
	procs.mu.Lock()
	procs.procs["late"] = &detachedProc{id: "late", running: true}
	procs.mu.Unlock()
	// The update found the process and gave up its build, but cannot store itself for later yet.
	d.agent.updateMu.Lock()
	finish <- struct{}{}
	staged("delete")
	procs.mu.Lock()
	delete(procs.procs, "late")
	procs.mu.Unlock()
	d.agent.updateMu.Unlock()
	if failure, _ := answer(2)["error"].(map[string]any); failure["code"] != "BUSY" {
		t.Fatalf("an update over a running process: %v; want BUSY", failure)
	}
	select {
	case <-downloading:
	case <-time.After(10 * time.Second):
		t.Fatal("nothing applies the deferred update")
	}
	finish <- struct{}{}
	select {
	case <-d.agent.stop:
	case <-time.After(10 * time.Second):
		t.Fatal("the deferred update was not applied")
	}
}

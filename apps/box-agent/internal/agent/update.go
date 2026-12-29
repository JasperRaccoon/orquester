package agent

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"errors"
	"fmt"
	"io"
	"net/http"
	"os"
	"path/filepath"
	"strings"
	"time"

	"orquester/box-agent/internal/wire"
)

// beginUpdate waits until no other update runs and claims the executable, so a slow download never
// competes with copies of itself. endUpdate gives it back; an installed update keeps it, since
// orq-agent stops then.
func (a *Agent) beginUpdate(ctx context.Context) error {
	for {
		a.updateMu.Lock()
		running := a.updating
		if running == nil {
			a.updating = make(chan struct{})
		}
		a.updateMu.Unlock()
		if running == nil {
			return nil
		}
		select {
		case <-running:
		case <-ctx.Done():
			return rpcErr("TIMEOUT", "another update is still running")
		case <-a.stop:
			return rpcErr("SHUTDOWN", "orq-agent is shutting down")
		}
	}
}

func (a *Agent) endUpdate() {
	a.updateMu.Lock()
	close(a.updating)
	a.updating = nil
	a.updateMu.Unlock()
}

// stageUpdate downloads a build as the only running update; installUpdate ends it.
func (a *Agent) stageUpdate(ctx context.Context, url, sha string) (string, error) {
	if err := a.beginUpdate(ctx); err != nil {
		return "", err
	}
	staged, err := a.downloadUpdate(ctx, url, sha)
	if err != nil {
		a.endUpdate()
	}
	return staged, err
}

// downloadUpdate fetches a build from the daemon with the box's own
// authentication, verifies its sha256 (`expected`, or the daemon's
// X-Orq-Agent-Sha256 header when none was given), and stages it next to the
// running executable. Returns the staged path.
func (a *Agent) downloadUpdate(ctx context.Context, rawURL, expected string) (string, error) {
	target := rawURL
	if strings.HasPrefix(target, "/") {
		target = httpBase(a.cfg.DaemonURL) + target
	}
	ctx, cancel := context.WithTimeout(ctx, 10*time.Minute)
	defer cancel()
	req, err := http.NewRequestWithContext(ctx, http.MethodGet, target, nil)
	if err != nil {
		return "", rpcErr("BAD_REQUEST", "bad update url")
	}
	if err := a.authorizeDownload(ctx, req); err != nil {
		return "", err
	}
	res, err := a.client.Do(req)
	if err != nil {
		return "", rpcErr("DOWNLOAD_FAILED", err.Error())
	}
	defer res.Body.Close()
	if res.StatusCode != http.StatusOK {
		return "", rpcErr("DOWNLOAD_FAILED", fmt.Sprintf("the daemon answered %d", res.StatusCode))
	}
	if expected == "" {
		expected = res.Header.Get("X-Orq-Agent-Sha256")
	}
	expected = strings.ToLower(strings.TrimSpace(expected))
	if len(expected) != 64 {
		return "", rpcErr("DOWNLOAD_FAILED", "no sha256 to verify the build against")
	}
	exe, err := executablePath()
	if err != nil {
		return "", err
	}
	tmp, err := os.CreateTemp(filepath.Dir(exe), "."+filepath.Base(exe)+".update-*")
	if err != nil {
		return "", rpcErr("UPDATE_FAILED", "cannot stage the update next to the executable: "+err.Error())
	}
	staged := tmp.Name()
	hash := sha256.New()
	_, copyErr := io.Copy(io.MultiWriter(tmp, hash), res.Body)
	closeErr := tmp.Close()
	if copyErr != nil || closeErr != nil {
		os.Remove(staged)
		return "", rpcErr("DOWNLOAD_FAILED", "download interrupted")
	}
	if got := hex.EncodeToString(hash.Sum(nil)); got != expected {
		os.Remove(staged)
		return "", rpcErr("CHECKSUM_MISMATCH", "the downloaded build does not match its sha256")
	}
	if err := os.Chmod(staged, 0o755); err != nil && !isWindows {
		os.Remove(staged)
		return "", err
	}
	return staged, nil
}

// authorizeDownload: the box credential, or a fresh GitHub OIDC token.
func (a *Agent) authorizeDownload(ctx context.Context, req *http.Request) error {
	a.authMu.Lock()
	credential, boxID := a.credential, a.boxID
	a.authMu.Unlock()
	if a.cfg.GithubOIDC {
		jwt, err := fetchGithubOIDC(ctx, daemonOrigin(a.cfg.DaemonURL))
		if err != nil {
			return rpcErr("DOWNLOAD_FAILED", err.Error())
		}
		req.Header.Set("Authorization", "GitHubOIDC "+jwt)
		req.Header.Set("X-Orq-Box-Id", boxID)
		return nil
	}
	if credential == "" {
		return rpcErr("DOWNLOAD_FAILED", "no box credential to download with")
	}
	req.Header.Set("Authorization", "Bearer "+credential)
	return nil
}

func executablePath() (string, error) {
	exe, err := os.Executable()
	if err != nil {
		return "", err
	}
	if resolved, err := filepath.EvalSymlinks(exe); err == nil {
		exe = resolved
	}
	return exe, nil
}

// errUpdateBusy: restarting would orphan detached processes' output.
var errUpdateBusy = errors.New("detached processes are running; not updating now")

// installUpdate moves the staged build over the executable; the caller then stops the agent with a
// restart request (main re-executes it). It refuses with errUpdateBusy when a detached process
// started during the download.
func (a *Agent) installUpdate(staged string) (err error) {
	defer func() {
		if err != nil {
			a.endUpdate()
		}
	}()
	a.startMu.Lock()
	defer a.startMu.Unlock()
	if a.procs.runningCount() > 0 {
		os.Remove(staged)
		return errUpdateBusy
	}
	exe, err := executablePath()
	if err == nil {
		err = replaceExecutable(staged, exe)
	}
	if err != nil {
		os.Remove(staged)
		return fmt.Errorf("installing the update: %w", err)
	}
	a.installed = true
	a.log.Printf("update installed; restarting")
	return nil
}

// selfUpdate downloads, installs and restarts in one go.
func (a *Agent) selfUpdate(ctx context.Context, url, sha string) error {
	if a.procs.runningCount() > 0 {
		return errUpdateBusy
	}
	staged, err := a.stageUpdate(ctx, url, sha)
	if err != nil {
		return err
	}
	if err := a.installUpdate(staged); err != nil {
		return err
	}
	a.stopWith(0, true)
	return nil
}

// applyPendingUpdate runs an update deferred by BUSY once nothing would be orphaned.
func (a *Agent) applyPendingUpdate() {
	a.updateMu.Lock()
	pending := a.pendingUpdate
	if pending == nil || a.procs.runningCount() > 0 {
		a.updateMu.Unlock()
		return
	}
	a.pendingUpdate = nil
	a.updateMu.Unlock()
	go func() {
		a.updateFailed(pending, a.selfUpdate(context.Background(), pending.URL, pending.SHA256))
	}()
}

// updateFailed defers `update` again when `err` is errUpdateBusy (unless the daemon asked for
// a newer one meanwhile) and logs any other failure; nil is no failure.
func (a *Agent) updateFailed(update *wire.UpdateParams, err error) {
	if err == nil {
		return
	}
	if !errors.Is(err, errUpdateBusy) {
		a.log.Printf("update failed: %v", err)
		return
	}
	a.updateMu.Lock()
	if a.pendingUpdate == nil {
		a.pendingUpdate = update
	}
	a.updateMu.Unlock()
	// The process may have ended before the update was put back.
	a.applyPendingUpdate()
}

// RestartEnv is the environment for the re-executed agent: the current one
// plus the secrets this process scrubbed but may still need (an unused
// bootstrap token, the Actions OIDC request env).
func (a *Agent) RestartEnv() []string {
	env := newEnvMap(os.Environ())
	a.authMu.Lock()
	if a.bootstrapToken != "" {
		env.set("ORQ_BOOTSTRAP_TOKEN", a.bootstrapToken)
	}
	a.authMu.Unlock()
	if oidcEnv.url != "" {
		env.set("ACTIONS_ID_TOKEN_REQUEST_URL", oidcEnv.url)
		env.set("ACTIONS_ID_TOKEN_REQUEST_TOKEN", oidcEnv.token)
	}
	return env.list()
}

// cleanupOldExecutable removes what a Windows update renamed aside.
func cleanupOldExecutable() {
	if exe, err := executablePath(); err == nil {
		_ = os.Remove(exe + ".old")
	}
}

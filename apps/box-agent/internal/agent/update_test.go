package agent

import (
	"context"
	"os"
	"path/filepath"
	"testing"
	"time"
)

func TestAnUpdateThatCannotBeInstalledLeavesTheExecutableAndTheNextUpdateItsTurn(t *testing.T) {
	a := &Agent{procs: newProcRegistry()}
	exe, err := executablePath()
	if err != nil {
		t.Fatal(err)
	}
	if err := a.beginUpdate(context.Background()); err != nil {
		t.Fatal(err)
	}
	if err := a.installUpdate(filepath.Join(filepath.Dir(exe), "no-such-build")); err == nil {
		t.Fatal("installing a build that does not exist reported no error")
	}
	if _, err := os.Stat(exe); err != nil {
		t.Fatalf("the executable is gone after a failed update: %v", err)
	}
	ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	defer cancel()
	if err := a.beginUpdate(ctx); err != nil {
		t.Fatalf("the failed update still blocks the next one: %v", err)
	}
}

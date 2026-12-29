package agent

import (
	"encoding/json"
	"errors"
	"io/fs"
	"os"
	"path/filepath"
	"testing"

	"orquester/box-agent/internal/wire"
)

func TestRenameNoReplace(t *testing.T) {
	dir := t.TempDir()
	path := func(name string) string { return filepath.Join(dir, name) }
	write := func(name, content string) {
		if err := os.WriteFile(path(name), []byte(content), 0o644); err != nil {
			t.Fatal(err)
		}
	}
	rename := func(from, to string) error {
		raw, _ := json.Marshal(map[string]any{"from": path(from), "to": path(to), "noReplace": true})
		_, err := handleFsRename(t.Context(), nil, nil, raw)
		return err
	}
	write("tmp", "mine")
	write("taken", "theirs")
	if err := rename("tmp", "taken"); toRPCError(err) == nil || toRPCError(err).Code != "EEXIST" {
		t.Fatalf("rename over a file: %v, want EEXIST", err)
	}
	if got, _ := os.ReadFile(path("taken")); string(got) != "theirs" {
		t.Fatalf("the file at the target became %q", got)
	}
	if err := rename("tmp", "free"); err != nil {
		t.Fatal(err)
	}
	if got, _ := os.ReadFile(path("free")); string(got) != "mine" {
		t.Fatalf("the moved file holds %q", got)
	}
	if _, err := os.Lstat(path("tmp")); !os.IsNotExist(err) {
		t.Fatalf("the source is still there: %v", err)
	}
}

func TestReaddirMarksWhatItMayNotStat(t *testing.T) {
	if os.Geteuid() <= 0 {
		t.Skip("root and Windows ignore a directory's mode")
	}
	dir := t.TempDir()
	if err := os.WriteFile(filepath.Join(dir, "f.txt"), []byte("hello"), 0o644); err != nil {
		t.Fatal(err)
	}
	// Its names can be read, what they name cannot.
	if err := os.Chmod(dir, 0o444); err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = os.Chmod(dir, 0o755) })
	raw, _ := json.Marshal(map[string]any{"path": dir})
	listed, err := handleFsReaddir(t.Context(), nil, nil, raw)
	if err != nil {
		t.Fatal(err)
	}
	if entries := listed.([]wire.FsDirEntry); len(entries) != 1 || entries[0] != (wire.FsDirEntry{Name: "f.txt", Kind: "file", Closed: true}) {
		t.Fatalf("listed %+v", entries)
	}
}

func TestClaimAndRename(t *testing.T) {
	dir := t.TempDir()
	from, taken, free := filepath.Join(dir, "tmp"), filepath.Join(dir, "taken"), filepath.Join(dir, "free")
	for path, content := range map[string]string{from: "mine", taken: "theirs"} {
		if err := os.WriteFile(path, []byte(content), 0o644); err != nil {
			t.Fatal(err)
		}
	}
	if err := claimAndRename(from, taken); !errors.Is(err, fs.ErrExist) {
		t.Fatalf("rename over a file: %v, want ErrExist", err)
	}
	if got, _ := os.ReadFile(taken); string(got) != "theirs" {
		t.Fatalf("the file at the target became %q", got)
	}
	if err := claimAndRename(filepath.Join(dir, "missing"), free); !errors.Is(err, fs.ErrNotExist) {
		t.Fatalf("rename of a missing file: %v, want ErrNotExist", err)
	}
	if _, err := os.Lstat(free); !os.IsNotExist(err) {
		t.Fatalf("a failed rename left its claim behind: %v", err)
	}
	if err := claimAndRename(from, free); err != nil {
		t.Fatal(err)
	}
	if got, _ := os.ReadFile(free); string(got) != "mine" {
		t.Fatalf("the moved file holds %q", got)
	}
	if _, err := os.Lstat(from); !os.IsNotExist(err) {
		t.Fatalf("the source is still there: %v", err)
	}
}

func TestChmodAppliesTheSpecialBits(t *testing.T) {
	if isWindows {
		t.Skip("Windows has no such mode bits")
	}
	dir := t.TempDir()
	raw, _ := json.Marshal(map[string]any{"path": dir, "mode": 0o7755})
	if _, err := handleFsChmod(t.Context(), nil, nil, raw); err != nil {
		t.Fatal(err)
	}
	info, err := os.Stat(dir)
	if err != nil {
		t.Fatal(err)
	}
	if got := nodeMode(info) & 0o7777; got != 0o7755 {
		t.Fatalf("mode = %o; want 7755", got)
	}
}

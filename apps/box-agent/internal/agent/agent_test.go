package agent

import (
	"context"
	"os"
	"path/filepath"
	"slices"
	"testing"

	"orquester/box-agent/internal/wire"
)

func TestRingKeepsNewestBytesAndReportsStart(t *testing.T) {
	r := newRing(10)
	r.append(1, []byte("hello"))
	r.append(2, []byte("world!"))
	start, total := r.bounds()
	if start != 1 || total != 11 {
		t.Fatalf("bounds = %d,%d; want 1,11", start, total)
	}
	// Offset 0 was overwritten: reported, never skipped silently.
	if _, data, _, _, _, overrun := r.read(0, 100); !overrun || data != nil {
		t.Fatalf("a read before the buffer start must report an overrun")
	}
	stream, data, next, _, _, _ := r.read(start, 100)
	if stream != 1 || string(data) != "ello" || next != 5 {
		t.Fatalf("first read = %d %q %d", stream, data, next)
	}
	stream, data, next, _, _, _ = r.read(next, 3)
	if stream != 2 || string(data) != "wor" || next != 8 {
		t.Fatalf("second read = %d %q %d", stream, data, next)
	}
	_, data, _, finished, wait, _ := r.read(11, 100)
	if data != nil || finished || wait == nil {
		t.Fatalf("read at the end should wait")
	}
	r.finish()
	select {
	case <-wait:
	default:
		t.Fatal("finish did not wake the reader")
	}
	if _, _, _, finished, _, _ := r.read(11, 100); !finished {
		t.Fatal("finished not reported")
	}
}

func TestConnectURL(t *testing.T) {
	cases := map[string]string{
		"https://d.example":       "wss://d.example/api/boxes/connect",
		"http://127.0.0.1:47931/": "ws://127.0.0.1:47931/api/boxes/connect",
		"https://d.example/t2":    "wss://d.example/t2/api/boxes/connect",
	}
	for in, want := range cases {
		got, err := connectURL(in)
		if err != nil || got != want {
			t.Errorf("connectURL(%q) = %q, %v; want %q", in, got, err, want)
		}
	}
	if origin := daemonOrigin("https://d.example:8443/t2"); origin != "https://d.example:8443" {
		t.Errorf("daemonOrigin = %q", origin)
	}
	if _, err := connectURL("ftp://x"); err == nil {
		t.Error("ftp must be refused")
	}
}

func TestWatchFollowsARootThatIsALinkToADirectory(t *testing.T) {
	target := t.TempDir()
	if err := os.MkdirAll(filepath.Join(target, "sub"), 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(target, "sub", "f"), nil, 0o644); err != nil {
		t.Fatal(err)
	}
	link := filepath.Join(t.TempDir(), "link")
	if err := os.Symlink(target, link); err != nil {
		t.Skip("no symlinks here:", err)
	}
	w := &watch{root: link, ctx: context.Background(), params: wire.WatchParams{Recursive: true}}
	sub := filepath.Join(link, "sub")
	var dirs []string
	if err := w.walkDirs(link, func(dir string) error { dirs = append(dirs, dir); return nil }); err != nil {
		t.Fatal(err)
	}
	if want := []string{link, sub}; !slices.Equal(dirs, want) {
		t.Errorf("walkDirs = %q; want %q", dirs, want)
	}
	seen := w.scan().entries
	for _, path := range []string{link, sub, filepath.Join(sub, "f")} {
		if _, ok := seen[path]; !ok {
			t.Errorf("scan misses %s", path)
		}
	}
}

func TestWatchIgnore(t *testing.T) {
	w := &watch{root: "/r", params: wire.WatchParams{Ignore: []string{"node_modules", "*.log", "build/out"}}}
	for path, want := range map[string]bool{
		"/r/node_modules/x/y.js": true,
		"/r/src/a.log":           true,
		"/r/build/out/z":         true,
		"/r/build/keep":          false,
		"/r/src/a.ts":            false,
	} {
		if got := w.ignored(path); got != want {
			t.Errorf("ignored(%s) = %v", path, got)
		}
	}
}

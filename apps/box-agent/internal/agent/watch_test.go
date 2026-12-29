package agent

import (
	"os"
	"path/filepath"
	"reflect"
	"testing"

	"orquester/box-agent/internal/wire"
)

// A tree over the entry cap loses its last path to a new earlier one: that path still exists.
func TestAPolledTreeOverTheCapReportsOnlyRealChanges(t *testing.T) {
	defer func(max int) { pollMaxItems = max }(pollMaxItems)
	pollMaxItems = 4 // the root and three files
	root := t.TempDir()
	write := func(name string) string {
		path := filepath.Join(root, name)
		if err := os.WriteFile(path, nil, 0o600); err != nil {
			t.Fatal(err)
		}
		return path
	}
	for _, name := range []string{"b", "c", "d", "e"} {
		write(name)
	}
	w := newWatch(nil, &Link{ctx: t.Context()}, wire.WatchParams{Path: root, Recursive: true})
	expect := func(previous, current pollScan, want ...wire.FsChange) {
		t.Helper()
		if got := pollChanges(previous, current); !reflect.DeepEqual(got, want) {
			t.Fatalf("changes = %v; want %v", got, want)
		}
	}
	first := w.scan()
	early := write("a")
	second := w.scan()
	expect(first, second, wire.FsChange{Path: early, Type: "create"})
	if err := os.Remove(early); err != nil {
		t.Fatal(err)
	}
	expect(second, w.scan(), wire.FsChange{Path: early, Type: "delete"})
}

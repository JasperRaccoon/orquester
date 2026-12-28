//go:build linux

package agent

import "testing"

func TestProcNetAddressesAreCanonical(t *testing.T) {
	for in, want := range map[string]string{
		"0100007F":                         "127.0.0.1",
		"00000000000000000000000000000000": "::",
		"00000000000000000000000001000000": "::1",
		"0000000000000000FFFF00000100007F": "127.0.0.1",
		"B80D0120000000000000000001000000": "2001:db8::1",
	} {
		if got := procNetAddress(in); got != want {
			t.Errorf("procNetAddress(%s) = %q; want %q", in, got, want)
		}
	}
}

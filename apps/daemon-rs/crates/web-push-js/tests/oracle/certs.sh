#!/bin/bash
# A throwaway authority and certificate for the names the tests ask for: `certs.sh <dir>` writes cert.pem and key.pem.
set -euo pipefail
mkdir -p "$1"
openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes -days 2 -subj /CN=localhost \
  -addext "subjectAltName=DNS:localhost,DNS:push.x,IP:127.0.0.1" -addext basicConstraints=critical,CA:FALSE \
  -keyout "$1/key.pem" -out "$1/cert.pem" 2>/dev/null

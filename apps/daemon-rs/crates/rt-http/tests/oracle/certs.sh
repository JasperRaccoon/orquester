#!/usr/bin/env bash
# certs.sh <dir> [selfs]: throwaway certificates for tls.mjs and tls_test.rs, or the self-signed one alone. Made anew each time: no key is kept.
set -e
D=${1:-.}; mkdir -p $D; cd $D
openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes -keyout selfs.key -out selfs.pem -days 3650 -subj "/CN=localhost" -addext "subjectAltName=DNS:localhost" 2>/dev/null
if [ "$2" = selfs ]; then exit; fi
ca() { openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes -keyout $1.key -out $1.pem -days 3650 -subj "/CN=$1" "${@:2}" 2>/dev/null; }
ca root; ca other
# Said outright: whether an openssl adds the key identifiers unasked differs by version, and a verdict on a wrong issuer depends on them.
IDS=$'subjectKeyIdentifier=hash\nauthorityKeyIdentifier=keyid'; NO_IDS=$'subjectKeyIdentifier=none\nauthorityKeyIdentifier=none'
leaf() { # name issuer san days ext
 openssl req -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes -keyout $1.key -out $1.csr -subj "/CN=$1.test" 2>/dev/null
 { [ -n "$3" ] && echo "subjectAltName=$3"; [ -n "$5" ] && echo "$5"; true; } > $1.ext
 openssl x509 -req -in $1.csr -CA $2.pem -CAkey $2.key -CAcreateserial -out $1.pem $4 -extfile $1.ext 2>/dev/null; }
leaf good root "DNS:localhost,DNS:*.wild.test,IP:127.0.0.1" "-days 3650" "$IDS"
leaf inter root "" "-days 3650" "basicConstraints=critical,CA:TRUE"$'\n'"$IDS"
leaf sub inter "DNS:localhost" "-days 3650" "$IDS"
dated() { # name start end
 openssl req -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes -keyout $1.key -out $1.csr -subj "/CN=$1.test" 2>/dev/null
 : > index.txt; echo 1000 > serial; mkdir -p new
 printf '[ca]\ndefault_ca=d\n[d]\ndir=.\ndatabase=index.txt\nserial=serial\nnew_certs_dir=new\ndefault_md=sha256\npolicy=p\nx509_extensions=e\n[p]\ncommonName=supplied\n[e]\nsubjectAltName=DNS:localhost\n%s\n' "$IDS" > ca.cnf
 openssl ca -batch -config ca.cnf -cert root.pem -keyfile root.key -in $1.csr -out $1.pem -notext -startdate $2 -enddate $3 2>/dev/null; }
dated old 20200101000000Z 20210101000000Z; dated future 20480101000000Z 20490101000000Z
# Without extensions it is a version 1 certificate, or, from a newer openssl, one that names the issuer's key unless told not to.
leaf cnonly root "" "-days 3650" ""
if openssl x509 -in cnonly.pem -noout -text | grep -q "Key Identifier"; then leaf cnonly root "" "-days 3650" "$NO_IDS"; fi
openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes -keyout wrong.key -out wrong.pem -days 3650 -subj "/CN=nope" -addext "subjectAltName=DNS:other.test,DNS:x.test" -addext "basicConstraints=critical,CA:FALSE" 2>/dev/null
cat good.pem root.pem > goodfull.pem; cat sub.pem inter.pem > subfull.pem; cat sub.pem inter.pem root.pem > suball.pem
# A root of the same name with another key.
openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes -keyout forged.key -out forged.pem -days 3650 -subj "/CN=root" 2>/dev/null

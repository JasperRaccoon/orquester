// The parsers and the router fastify is made of, each on its own: node units.mjs
import { createRequire } from "node:module";
import { writeFileSync } from "node:fs";
import { daemon, here } from "./apps.mjs";
const fastify = createRequire(daemon.resolve("fastify"));
const FindMyWay = fastify("find-my-way");
const querystring = createRequire(fastify.resolve("find-my-way"))("fast-querystring");
const { safeParse } = fastify("fast-content-type-parse");
const secureJson = fastify("secure-json-parse");
const proxyAddr = fastify("proxy-addr");
const ipaddr = createRequire(fastify.resolve("proxy-addr"))("ipaddr.js");
const negotiate = createRequire(daemon.resolve("@fastify/static"))("@fastify/accept-negotiator").negotiate;

let seed = 7;
const random = (n) => { seed = (Math.imul(seed, 1103515245) + 12345) >>> 0; return (seed >>> 8) % n; };
const pick = (list) => list[random(list.length)];
const attempt = (f) => { try { return f(); } catch (e) { return { error: `${e.name}: ${e.message}` }; } };

const router = (options, routes, urls) => {
  const made = FindMyWay({ ...options, onBadUrl: () => {} });
  const added = routes.map((path, i) => attempt(() => { made.on("GET", path, () => {}, i + 1); return null; }));
  const found = urls.map((url) => {
    const route = made.find("GET", url, {});
    if (route === null) return "none";
    // What `onBadUrl` made has neither a store nor a query.
    if (!route.searchParams) return "bad";
    return { store: route.store, params: Object.entries(route.params).filter(([, value]) => value !== undefined), query: Object.entries(route.searchParams) };
  });
  return { options, routes, added, urls, found };
};
const segments = ["a", "ab", "abc", "b", ":x", ":y", ":x.:y", ":x-:y", ":x.js", "a:x", ":x(^\\d+$)", ":x(^\\d+)b", "::v", "*", "é", "%20", "A", "", ":z?"];
const pieces = ["a", "ab", "abc", "b", "12", "12b", "a.b", "a-b", "a.b-c", "x.js", ":v", "%61", "%2F", "%25", "é", "%C3%A9", "A", "", "%zz", "%", "a%2", "a;b", "%3F", "%23", "a?b", "#f"];
const routers = [];
for (let i = 0; i < 150; i++) {
  const routes = Array.from({ length: 1 + random(9) }, () => "/" + Array.from({ length: 1 + random(3) }, () => pick(segments)).join("/"));
  const urls = Array.from({ length: 25 }, () => "/" + Array.from({ length: 1 + random(4) }, () => pick(pieces)).join("/") + pick(["", "", "", "/", "?q=1&q=%20"]));
  const options = pick([{}, {}, { ignoreTrailingSlash: true }, { ignoreDuplicateSlashes: true }, { caseSensitive: false }, { useSemicolonDelimiter: false }, { maxParamLength: 2 }]);
  routers.push(router({ useSemicolonDelimiter: true, ...options }, routes, urls));
}
routers.push(router({}, ["*", "/a", "", "a", "/*/b", "/a/:x(", "/a/:x(()"], ["/a", "/b", "*", "", "x", "http://h/a", "https://h/zz", "ftp://h/a"]));

const texts = ["", "a", "a=", "=a", "=", "&", "&&a=1&", "a=1&a=2&a=3", "a+b=c+d", "%61=%62", "a=%", "%=a", "a=%zz+b", "a=b=c", "é=ü", "%C3%A9=%C3", "a[]=1&a[]=2", "2=x&1=y", "__proto__=1", "constructor=1&constructor=2", "a=%2B", "?a=1", "a;b=1"];
const types = ["application/json", "Application/JSON; Charset=UTF-8", "text/plain;charset=\"utf-8\"", "text/plain; a=\"x\\\"y\"", "text/plain; a=b; a=c", "text/plain;", "text/plain; ", "text/plain ; a=1 ;b=2", "text", "", ";", " text/plain ", "a/b/c", "a/b c", "text/plain; a", "text/plain; a=", "text/plain; a=\"", "text/plain; a=b c", "text/é", "text/plain; é=1", "text/plain; a=é", "text/plain; a=\"é\"", "a_b/c.d+e; x=y", "text/plain;a=b;c", "te`xt/plain", "text/plain; a`b=c`d"];
const jsons = ['{"a":1}', '{"__proto__":1}', '{"a":{"__proto__":{}}}', '[{"\\u005f_proto__":1}]', '{"a":"__proto__"}', '{"constructor":{"prototype":1}}', '{"constructor":{"x":1}}', '{"constructor":"prototype"}', '{"constructor":null}', '{"a":[{"constructor":{"prototype":{}}}]}', '{"x":"\\"__proto__\\":"}', "{", "\ufeff{}", "", "1", "null", '"__proto__":'];
const trusts = ["127.0.0.1", "loopback", "loopback, 10.0.0.0/8", "linklocal,uniquelocal", "10.0.0.0/255.0.0.0", "::1", "fe80::/10", "::ffff:10.0.0.1", "::ffff:10.0.0.0/104", "0x7f.0.0.1", "017.0.0.1", "10.0.0.1/33", "10.0.0.1/0", "10.0.0.1/x", "nope", "", "10.0.0.0/255.0.255.0", "fe80::/129", "10.1", "1.2.3.4/24,5.6.7.0/24", "10.0.0.1/", "::/ffff::"];
const peers = ["127.0.0.1", "::ffff:127.0.0.1", "10.0.0.1", "::1", "169.254.1.1", "8.8.8.8", "fe80::1", "15.0.0.1"];
const chains = [undefined, "", "1.2.3.4", "1.2.3.4, 10.0.0.9", "1.2.3.4,127.0.0.1 ,::1", "junk, 127.0.0.1", ",,1.1.1.1", "\t2.2.2.2\t", "10.0.0.2, 1.2.3.200, 5.6.7.8", "::ffff:10.2.2.2, ::ffff:127.0.0.1"];
// `getTrustProxyFn` of fastify's lib/request.js.
const compile = (text) => proxyAddr.compile(text.split(",").map((it) => it.trim()));
const ips = ["1.2.3.4", "0x1.2.3.4", "01.2.3.4", "08.1.1.1", "1.2.3", "1.2", "16909060", "0x01020304", "256.1.1.1", "1.2.3.4.5", "", "::", "::1", "1::2::3", "1:2:3:4:5:6:7:8", "1:2:3:4:5:6:7", "::ffff:1.2.3.4", "1:2:3:4:5:6:1.2.3.4", "fe80::1%eth0", "fe80::1%", "::g", "1.2.3.4 ", "4294967296", "::1.2.3.4", "64:ff9b::1.2.3.4", "::ffff:1.2.3", "0x100.1.1.1", "-1.1.1.1", "::", "1::", "::1::", "1:::2", "12345::", ":1", "1:", ":", "::ffff:1.2.3.4%1", "::ffff:01.0x2.3.4", "1::2:1.2.3.4", "019.1.1.1", "0", "00", "1:2:3:4:5:6:7::8", "1:2:3:4:5:6::7", "1::2:3:4:5:6:7:8:9"];
const accepts = ["", "*", "br", "gzip", "gzip, br", "gzip;q=0.5,br;q=0.4", "deflate;q=0.9, gzip;q=0.9", "br;q=0, *", "identity", "gzip;q=0", "x, y;q=1, gzip", "gzip gzip2, br;q=0.2", "br;q=abc", "br;q=0.5x,gzip;q=.6", "br ; q = 1", "BR", ",,br", ";q=1,gzip", "deflate, gzip;q=1.0, *;q=0.5"];

const golden = {
  routers,
  querystrings: texts.map((text) => [text, Object.entries(querystring.parse(text))]),
  types: types.map((text) => { const { type, parameters } = safeParse(text); return [text, type, Object.entries(parameters)]; }),
  jsons: jsons.map((text) => [text, attempt(() => ({ value: secureJson.parse(text) }))]),
  proxies: trusts.map((trust) => {
    const fn = trust === "" ? null : attempt(() => compile(trust));
    if (fn?.error) return { trust, error: fn.error };
    if (!fn) return { trust, all: [] };
    return { trust, all: peers.flatMap((peer) => chains.map((chain) => {
      const req = { headers: chain === undefined ? {} : { "x-forwarded-for": chain }, connection: { remoteAddress: peer }, socket: { remoteAddress: peer } };
      return [peer, chain ?? null, proxyAddr.all(req, fn)];
    })) };
  }),
  ips: ips.map((text) => [text, ipaddr.isValid(text) ? ipaddr.parse(text).toByteArray() : null]),
  accepts: accepts.map((text) => text.toLowerCase().replaceAll("*", "gzip")).map((text) => [text, negotiate(text, ["br", "gzip", "deflate"])])
};
writeFileSync(`${here}/../golden/units.json`, `${JSON.stringify(golden)}\n`);

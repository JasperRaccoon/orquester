"""Writes the parquet files and compressed streams the oracle reads: python3 fixtures.py <out dir> (pyarrow 25)."""
import base64, datetime as dt, decimal, json, os, random, struct, sys, uuid
import pyarrow as pa, pyarrow.parquet as pq

out = sys.argv[1]
os.makedirs(out, exist_ok=True)
random.seed(7)
D = decimal.Decimal


def write(name, table, **kw):
    kw.setdefault("compression", "none")
    pq.write_table(table, f"{out}/{name}.parquet", **kw)


def field(name, values, type, nullable=True):
    return pa.field(name, type, nullable=nullable), pa.array(values, type)


def table(*fields, metadata=None):
    return pa.Table.from_arrays([a for _, a in fields], schema=pa.schema([f for f, _ in fields], metadata=metadata))


words = ["", "a", "héllo", "日本語", "😀 emoji", "nul\0byte", "a" * 40, "\ufeffbom", "tab\t\"quote\"\\"]
numbers = table(
    field("bool", [True, False, None, True, True], pa.bool_()),
    field("i8", [-128, 127, None, 0, 1], pa.int8()),
    field("i16", [-32768, 32767, None, 0, 1], pa.int16()),
    field("i32", [-2147483648, 2147483647, None, 0, 1], pa.int32()),
    field("i64", [-(2**63), 2**63 - 1, None, 0, 2**53 + 1], pa.int64()),
    field("u8", [255, 128, None, 0, 1], pa.uint8()),
    field("u16", [65535, 32768, None, 0, 1], pa.uint16()),
    field("u32", [2**32 - 1, 2**31, None, 0, 1], pa.uint32()),
    field("u64", [2**64 - 1, 2**63, None, 0, 1], pa.uint64()),
    field("f16", [1.5, float("nan"), None, -0.0, 6e-8], pa.float16()),
    field("f32", [0.1, float("inf"), None, -0.0, 1e-45], pa.float32()),
    field("f64", [0.1, float("-inf"), None, -0.0, 5e-324], pa.float64()),
    field("f64b", [1e21, 1e-7, 123456789012345680000.0, 1.7976931348623157e308, float("nan")], pa.float64(), False),
)
logical = table(
    field("s", ["", "héllo", None, "\ufeffbom", "😀"], pa.string()),
    field("ls", ["", "日本", None, "x", "nul\0"], pa.large_string()),
    field("bin", [b"", b"\xff\xfe", None, b"ok", b"\xe2\x82"], pa.binary()),
    field("fixed", [b"abcd", b"\0\0\0\0", None, b"\xff\xff\xff\xff", b"wxyz"], pa.binary(4)),
    field("d32", [D("1.23"), D("-9999999.99"), None, D("0.00"), D("0.07")], pa.decimal32(9, 2)),
    field("d64", [D("1.234"), D("-999999999999999.999"), None, D("0.001"), D("-0.007")], pa.decimal64(18, 3)),
    field("d128", [D("12345678901234567890.123456"), D("-1.000001"), None, D("0"), D("3.3")], pa.decimal128(38, 6)),
    field("d256", [D("1e40"), D("-1.5"), None, D("0"), D("2")], pa.decimal256(60, 10)),
    field("d0", [D("123"), D("-1"), None, D("0"), D("99999")], pa.decimal128(5, 0)),
    field("d25", [D("1e-25"), D("-1"), None, D("0"), D("9.99")], pa.decimal128(38, 25)),
    field("date", [dt.date(1970, 1, 1), dt.date(1, 1, 1), None, dt.date(9999, 12, 31), dt.date(2024, 2, 29)], pa.date32()),
    field("date64", [dt.date(1970, 1, 2), dt.date(1900, 1, 1), None, dt.date(2100, 1, 1), dt.date(2024, 2, 29)], pa.date64()),
    field("t32", [dt.time(1, 2, 3), dt.time(0), None, dt.time(23, 59, 59), dt.time(12)], pa.time32("ms")),
    field("t64", [1, 0, None, 86399999999, 5], pa.time64("us")),
    field("t64n", [1, 0, None, 86399999999999, 5], pa.time64("ns")),
    field("dur", [1, -1, None, 2**60, 0], pa.duration("ns")),
    field("dict", ["a", "b", None, "a", "b"], pa.dictionary(pa.int32(), pa.string())),
    field("uuid", [uuid.UUID(int=i).bytes if i else None for i in (1, 2**127, 0, 2**128 - 1, 7)], pa.binary(16)),
    field("json", ['{"b":1,"a":[1,2.5,null,true]}', "[]", None, '"s"', "-1"], pa.string()),
    field("null", [None] * 5, pa.null()),
)
stamps = [0, -1, None, 1700000000123456789, 2**62, -(2**62), 999, 1500]
times = table(
    *[field(f"ts_{u}{'_utc' if tz else ''}", [None if v is None else v // d for v in stamps], pa.timestamp(u, tz)) for u, d in (("s", 10**10), ("ms", 10**6), ("us", 10**3), ("ns", 1)) for tz in (None, "UTC")]
)
i32, i64, s = pa.int32(), pa.int64(), pa.string()
nested = table(
    field("list", [[1, 2], [], None, [None], [3, None, 4]], pa.list_(i32)),
    field("list_req", [[1, 2], [], [5], [6], [3, 4]], pa.list_(pa.field("element", i32, False)), False),
    field("list2", [[["a"], [], None], [], None, [["b", None], ["c"]], [None]], pa.list_(pa.list_(s))),
    field("list3", [[[[1], []], []], None, [None], [[None, [2, None]]], []], pa.list_(pa.list_(pa.list_(i32)))),
    field("struct", [{"a": 1, "b": "x"}, {"a": None, "b": None}, None, {"a": 2, "b": None}, {"a": 3, "b": "y"}], pa.struct([("a", i32), ("b", s)])),
    field("struct_req", [{"a": i, "10": str(i), "2": i} for i in range(5)], pa.struct([pa.field("a", i32, False), pa.field("10", s, False), pa.field("2", i64)]), False),
    field("struct2", [{"s": {"x": 1}}, {"s": None}, None, {"s": {"x": None}}, {"s": {"x": 5}}], pa.struct([("s", pa.struct([("x", i32)]))])),
    field("struct_list", [{"l": [1, 2], "z": 1}, {"l": None, "z": 2}, None, {"l": [], "z": None}, {"l": [None], "z": 3}], pa.struct([("l", pa.list_(i32)), ("z", i32)])),
    field("list_struct", [[{"a": 1, "b": "x"}, {"a": None, "b": None}], [], None, [None], [{"a": 2, "b": "z"}, None]], pa.list_(pa.struct([("a", i32), ("b", s)]))),
    field("list_struct_list", [[{"l": [1], "k": 1}, {"l": [], "k": 2}], [], None, [None], [{"l": None, "k": 3}, {"l": [None, 7], "k": None}]], pa.list_(pa.struct([("l", pa.list_(i32)), ("k", i32)]))),
    field("map", [[("a", 1), ("b", None)], [], None, [("a", 1), ("a", 2)], [("10", 1), ("2", 2), ("x", 3)]], pa.map_(s, i32)),
    field("map_int", [[(1, "x")], [], None, [(3, None), (1, "y")], [(7, "z")]], pa.map_(i32, s)),
    field("map_list", [[("a", [1, None])], [], None, [("b", None), ("c", [])], [("d", [2])]], pa.map_(s, pa.list_(i32))),
    field("map_struct", [[("a", {"p": 1, "q": "r"})], [], None, [("b", None)], [("c", {"p": None, "q": None})]], pa.map_(s, pa.struct([("p", i32), ("q", s)]))),
    field("list_map", [[[("a", 1)], []], [], None, [None], [[("b", None)]]], pa.list_(pa.map_(s, i32))),
    field("map_map", [[("a", [("b", 1)])], [], None, [("c", None)], [("d", [])]], pa.map_(s, pa.map_(s, i32))),
    field("struct_map", [{"m": [("a", 1)]}, {"m": []}, None, {"m": None}, {"m": [("z", None)]}], pa.struct([("m", pa.map_(s, i32))])),
)
write("numbers", numbers)
write("logical", logical)
write("logical_v2", logical, data_page_version="2.0", use_dictionary=False)
write("times", times, coerce_timestamps=None)
write("times_v1", times, version="1.0", coerce_timestamps="ms", allow_truncated_timestamps=True)
write("times_v24", times, version="2.4", coerce_timestamps="us", allow_truncated_timestamps=True)
write("int96", times, use_deprecated_int96_timestamps=True)
write("nested", nested)
write("nested_v2", nested, data_page_version="2.0", use_dictionary=False, use_compliant_nested_type=False)
write("empty", numbers.slice(0, 0))
write("no_columns", pa.table({}))
write("one", pa.table({"x": pa.array([1], i32)}))
write("lists", table(field("r", [[1, 2], [], [5], [6, 7, 8]], pa.list_(pa.field("element", i32, False)), False), field("k", [1, 2, 3, 4], i32, False)), use_dictionary=False)
write("names", table(field("10", [1, 2], i32), field("2", ["a", "b"], s), field("__proto__", [3, 4], i32), field("a.b", [5, 6], i32), field("ünï", [7, 8], i32), field("", [9, 9], i32), field("constructor", [1, 1], i32)))
write("dup", table(field("x", [1, 2], i32), field("x", ["a", "b"], s)))
write("interval", table(field("i", [struct.pack("<III", 1, 2, 3), None, struct.pack("<III", 2**32 - 1, 0, 500)], pa.binary(12))))

n = 330
def sprinkle(values):
    return [None if i % 11 == 3 else v for i, v in enumerate(values)]
def encodings(nulls):
    f = sprinkle if nulls else (lambda v: v)
    walk32, walk64, x = [], [], 0
    for i in range(n):
        x += random.choice([1, 2, -3, 1000, 0, 0])
        walk32.append(x if i % 97 else random.randint(-(2**31), 2**31 - 1))
        walk64.append(x * 10**12 if i % 97 else random.randint(-(2**63), 2**63 - 1))
    texts = [f"prefix/{i // 50}/{'x' * (i % 9)}{i}é" for i in range(n)]
    return [
        ("b", f([(i // 40) % 2 == 0 or i % 13 == 0 for i in range(n)]), pa.bool_(), "RLE"),
        ("bp", f([i % 3 == 0 for i in range(n)]), pa.bool_(), "PLAIN"),
        ("d32", f(walk32), i32, "DELTA_BINARY_PACKED"),
        ("d64", f(walk64), i64, "DELTA_BINARY_PACKED"),
        ("dts", f([1700000000000 + 1000 * i for i in range(n)]), pa.timestamp("ms", "UTC"), "DELTA_BINARY_PACKED"),
        ("dl", f(texts), s, "DELTA_LENGTH_BYTE_ARRAY"),
        ("db", f(texts), s, "DELTA_BYTE_ARRAY"),
        ("dbf", f([b"pre%05d" % (i // 3) for i in range(n)]), pa.binary(8), "DELTA_BYTE_ARRAY"),
        ("bs32", f([i / 7 for i in range(n)]), pa.float32(), "BYTE_STREAM_SPLIT"),
        ("bs64", f([i / 7 for i in range(n)]), pa.float64(), "BYTE_STREAM_SPLIT"),
        ("bsi32", f(walk32), i32, "BYTE_STREAM_SPLIT"),
        ("bsi64", f(walk64), i64, "BYTE_STREAM_SPLIT"),
        ("bsf", f([struct.pack(">I", i * 77) for i in range(n)]), pa.binary(4), "BYTE_STREAM_SPLIT"),
        ("bs16", f([i / 8 for i in range(n)]), pa.float16(), "BYTE_STREAM_SPLIT"),
        ("p32", f(walk32), i32, "PLAIN"),
    ]
for nulls in (False, True):
    cols = encodings(nulls)
    t = table(*[field(a, v, ty, nulls) for a, v, ty, _ in cols])
    for version in ("1.0", "2.0"):
        write(f"encodings_{'opt' if nulls else 'req'}_v{version[0]}", t, use_dictionary=False, column_encoding={a: e for a, _, _, e in cols}, data_page_version=version, data_page_size=900, write_batch_size=64)
small = table(*[field(a, v[:20], ty) for a, v, ty, _ in encodings(True)])
write("encodings_small", small, use_dictionary=False, column_encoding={a: e for a, _, _, e in encodings(True)}, data_page_version="2.0")
low = table(
    field("s", sprinkle([words[i % len(words)] for i in range(n)]), s),
    field("i", sprinkle([i % 300 for i in range(n)]), i64),
    field("l", [None if i % 9 == 4 else [i % 5] * (i % 4) for i in range(n)], pa.list_(i32)),
    field("runs", [i // 100 for i in range(n)], i32),
)
write("dictionary_v1", low, data_page_size=300, write_batch_size=50)
write("dictionary_v2", low, data_page_version="2.0", data_page_size=300, write_batch_size=50)
write("dictionary_fallback", pa.table({"s": [f"value {i}" for i in range(n)]}), dictionary_pagesize_limit=600, data_page_size=400, write_batch_size=50)
groups = pa.table({"id": pa.array(range(95), i64), "name": [f"row-{i:02}" for i in range(95)], "tags": [[f"t{i}", "x"][: i % 3] for i in range(95)], "v": [i / 4 for i in range(95)]})
write("groups", groups, row_group_size=20, write_page_index=True, write_page_checksum=True, sorting_columns=[pq.SortingColumn(0)], store_decimal_as_integer=True)
geo = json.dumps({"version": "1.1.0", "primary_column": "g", "columns": {"g": {"encoding": "WKB", "geometry_types": []}, "h": {"encoding": "WKB", "edges": "spherical", "crs": {"id": {"authority": "EPSG", "code": 4326}}}, "zz": {"encoding": "WKB"}}})
def wkb(kind, body, e="<"):
    return struct.pack(e + "BI", 1 if e == "<" else 0, kind) + body
pt = lambda *c, e="<": struct.pack(f"{e}{len(c)}d", *c)
ring = lambda *p, e="<": struct.pack(e + "I", len(p)) + b"".join(pt(*q, e=e) for q in p)
shapes = [
    wkb(1, pt(1, 2)), wkb(1, pt(-1.5, 2.25, e=">"), ">"), wkb(1001, pt(1, 2, 3)), wkb(2001, pt(1, 2, 4)), wkb(3001, pt(1, 2, 3, 4)),
    wkb(0x80000001, pt(1, 2, 3)), wkb(0x20000001, struct.pack("<I", 4326) + pt(1, 2)), wkb(2, ring((0, 0), (1, 1))), wkb(3, struct.pack("<I", 2) + ring((0, 0), (1, 0), (1, 1), (0, 0)) + ring()),
    wkb(4, struct.pack("<I", 2) + wkb(1, pt(1, 2)) + wkb(1, pt(3, 4))), wkb(5, struct.pack("<I", 1) + wkb(2, ring((0, 0), (1, 1)))),
    wkb(6, struct.pack("<I", 1) + wkb(3, struct.pack("<I", 1) + ring((0, 0), (1, 0), (0, 0)))), wkb(7, struct.pack("<I", 2) + wkb(1, pt(9, 9)) + wkb(2, ring((5, 5)))), None,
    wkb(7, struct.pack("<I", 0)), wkb(1, pt(float("nan"), float("nan"))),
]
write("geo", table(field("g", shapes, pa.binary()), field("h", shapes, pa.binary()), field("p", shapes, pa.binary()), metadata={"geo": geo}))
for i, bad in enumerate([b"", b"\1", wkb(9, b""), wkb(1, b"\0"), wkb(2, struct.pack("<I", 2**31)), wkb(1008, b""), wkb(15, b"")]):
    write(f"geo_bad{i}", table(field("g", [bad], pa.binary()), metadata={"geo": geo}))
write("geo_meta", table(field("g", [b"x"], pa.binary()), metadata={"geo": "{nope"}))

# Variant: metadata, value; and shredded.
def vmeta(*names, sorted_=0):
    enc = [x.encode() for x in names]
    off = [0]
    for x in enc:
        off.append(off[-1] + len(x))
    return bytes([1 | sorted_ << 4, len(enc)]) + bytes(off) + b"".join(enc)
prim = lambda t, b=b"": bytes([t << 2]) + b
short = lambda x: bytes([len(x.encode()) << 2 | 1]) + x.encode()
def varr(*items):
    off = [0]
    for x in items:
        off.append(off[-1] + len(x))
    return bytes([3, len(items)]) + bytes(off) + b"".join(items)
def vobj(ids, *items):
    off = [0]
    for x in items:
        off.append(off[-1] + len(x))
    return bytes([2, len(items)]) + bytes(ids) + bytes(off) + b"".join(items)
m = vmeta("a", "b", "10")
values = [
    prim(0), prim(1), prim(2), prim(3, b"\xff"), prim(4, struct.pack("<h", -300)), prim(5, struct.pack("<i", 70000)), prim(6, struct.pack("<q", 2**60)), prim(7, struct.pack("<d", 1.5)),
    prim(8, b"\2" + struct.pack("<i", 12345)), prim(9, b"\3" + struct.pack("<q", -12345)), prim(10, b"\4" + (10**20).to_bytes(16, "little", signed=True)), prim(10, b"\1" + (-(10**20)).to_bytes(16, "little", signed=True)),
    prim(11, struct.pack("<i", 19000)), prim(12, struct.pack("<q", 1700000000123456)), prim(13, struct.pack("<q", 1700000000123456)), prim(14, struct.pack("<f", 0.5)), prim(15, struct.pack("<I", 3) + b"\1\2\3"),
    prim(16, struct.pack("<I", 5) + "héll".encode()), prim(17, struct.pack("<q", 86399000000)), prim(18, struct.pack("<q", 1700000000123456789)), prim(19, struct.pack("<q", 1700000000123456789)), prim(20, uuid.UUID(int=5).bytes),
    short(""), short("héy"), varr(), varr(prim(1), short("x"), varr(prim(0))), vobj([]), vobj([0, 1, 2], prim(3, b"\1"), short("z"), vobj([1], prim(2))),
]
variant = pa.struct([pa.field("metadata", pa.binary(), False), pa.field("value", pa.binary())])
write("variant", table(field("v", [{"metadata": m, "value": v} for v in values] + [None, {"metadata": m, "value": None}], variant)))
for i, bad in enumerate([b"", prim(21), prim(5, b"\0"), prim(16, struct.pack("<I", 99) + b"x"), vobj([9], prim(1)), bytes([3, 200])]):
    write(f"variant_bad{i}", table(field("v", [{"metadata": m, "value": bad}], variant)))
# Nesting nobody's stack holds.
deep = {"compression": "zstd", "write_statistics": False, "use_dictionary": False}
write("geo_deep", table(field("g", [struct.pack("<BII", 1, 7, 1) * 50000], pa.binary()), metadata={"geo": geo}), **deep)
write("variant_deep", table(field("v", [{"metadata": m, "value": bytes([3, 1, 0, 9]) * 50000 + b"\0"}], variant)), **deep)
shred = pa.struct([pa.field("metadata", pa.binary(), False), pa.field("value", pa.binary()), pa.field("typed_value", pa.struct([pa.field("a", pa.struct([("value", pa.binary()), ("typed_value", i64)]), False), pa.field("b", pa.struct([("value", pa.binary()), ("typed_value", s)]), False)]))])
none = {"value": None, "typed_value": None}
write("variant_shredded", table(field("v", [
    {"metadata": m, "value": None, "typed_value": {"a": {"value": None, "typed_value": 7}, "b": {"value": None, "typed_value": "x"}}},
    {"metadata": m, "value": vobj([2], prim(1)), "typed_value": {"a": {"value": short("odd"), "typed_value": None}, "b": none}},
    {"metadata": m, "value": short("whole"), "typed_value": None}, None,
    {"metadata": m, "value": None, "typed_value": {"a": none, "b": none}},
], shred)))
shred_list = pa.struct([pa.field("metadata", pa.binary(), False), pa.field("value", pa.binary()), pa.field("typed_value", pa.list_(pa.field("element", pa.struct([("value", pa.binary()), ("typed_value", s)]), False)))])
write("variant_list", table(field("v", [
    {"metadata": m, "value": None, "typed_value": [{"value": None, "typed_value": "x"}, {"value": prim(0), "typed_value": None}]},
    {"metadata": m, "value": prim(1), "typed_value": None}, {"metadata": m, "value": None, "typed_value": []},
], shred_list)))

text = pa.table({"t": [f"row {i} " + " ".join(random.choices(["the", "and", "time", "people", "Parquet", "world", "0123", "ünï"], k=8)) for i in range(400)], "n": [random.random() for _ in range(400)]})
for codec in ("snappy", "gzip", "brotli", "zstd", "lz4"):
    write(f"codec_{codec}", text, compression=codec, use_dictionary=False)
    write(f"codec_{codec}_v2", low, compression=codec, data_page_version="2.0", data_page_size=2000, write_batch_size=100)
    write(f"codec_{codec}_small", small.slice(0, 12), compression=codec, use_dictionary=False)

payloads = [b"", b"a", b"hello hello hello hello hello", b"\0" * 5000, bytes(random.randbytes(300)), " ".join(random.choices(words + ["the ", "of and "], k=600)).encode(), bytes(i * i % 251 for i in range(70000)), b"0123456789abcdef" * 5000 + random.randbytes(200)]
json.dump({"payloads": [base64.b64encode(p).decode() for p in payloads], **{c: [base64.b64encode(pa.Codec(c).compress(p, asbytes=True)).decode() for p in payloads] for c in ("snappy", "lz4_raw", "lz4")}}, open(f"{out}/streams.json", "w"))

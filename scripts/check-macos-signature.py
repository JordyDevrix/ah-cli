"""Check a macOS executable's code signature the way macOS does for ad-hoc signed code: every page hash in
its CodeDirectory must match the file. Also prints the libraries it loads and the minimum macOS version.

Used by the release workflow, which builds the macOS binaries on Linux, where Apple's codesign isn't there:
    python3 scripts/check-macos-signature.py <binary>     exit 0 when the signature is valid
"""
import hashlib, struct, sys

d = open(sys.argv[1], 'rb').read()
magic, cpu, _, _, ncmds, _, _, _ = struct.unpack_from('<8I', d, 0)
assert magic == 0xfeedfacf, 'not a 64-bit Mach-O file'
off, sig, libs, minos = 32, None, [], None
for _ in range(ncmds):
    cmd, size = struct.unpack_from('<2I', d, off)
    if cmd == 0x1d:  # LC_CODE_SIGNATURE
        sig = struct.unpack_from('<2I', d, off + 8)
    elif cmd in (0xc, 0x80000018):  # LC_LOAD_DYLIB, LC_LOAD_WEAK_DYLIB
        name_off = struct.unpack_from('<I', d, off + 8)[0]
        libs.append(d[off + name_off:off + size].split(b'\0')[0].decode())
    elif cmd == 0x32:  # LC_BUILD_VERSION
        v = struct.unpack_from('<I', d, off + 12)[0]
        minos = f'{v >> 16}.{(v >> 8) & 0xff}'
    elif cmd == 0x24:  # LC_VERSION_MIN_MACOSX, the older form
        v = struct.unpack_from('<I', d, off + 8)[0]
        minos = f'{v >> 16}.{(v >> 8) & 0xff}'
    off += size
print('loads:', ', '.join(libs))
print('minimum macOS:', minos)
if not sig:
    print('signature: MISSING'); sys.exit(1)
dataoff, datasize = sig
blob = d[dataoff:dataoff + datasize]
smagic, _, count = struct.unpack_from('>3I', blob, 0)
assert smagic == 0xfade0cc0, 'not an embedded signature'
for i in range(count):
    btype, boff = struct.unpack_from('>2I', blob, 12 + 8 * i)
    if btype != 0:  # the CodeDirectory
        continue
    cd = blob[boff:]
    (cmagic, _, version, flags, hash_off, ident_off, nspecial, ncode, code_limit, hash_size, hash_type, _,
     page_shift) = struct.unpack_from('>9I4B', cd, 0)
    assert cmagic == 0xfade0c02
    ident = cd[ident_off:cd.index(b'\0', ident_off)].decode()
    algo = {1: hashlib.sha1, 2: hashlib.sha256}[hash_type]
    page = 1 << page_shift
    bad = sum(algo(d[p * page:min((p + 1) * page, code_limit)]).digest()[:hash_size]
              != cd[hash_off + p * hash_size:hash_off + (p + 1) * hash_size] for p in range(ncode))
    adhoc = bool(flags & 0x2)
    print(f'signature: {"ad hoc" if adhoc else "flags " + hex(flags)}, id {ident}, {ncode} pages, '
          f'covers {code_limit} of {dataoff} bytes before it, {bad} bad page hashes')
    sys.exit(0 if bad == 0 and code_limit == dataoff else 1)
print('signature: no CodeDirectory'); sys.exit(1)

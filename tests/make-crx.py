#!/usr/bin/env python3
"""Pack an extension directory as a signed CRX3 file (original tool, MPL-2.0).

    python3 -I tests/make-crx.py EXT_DIR OUT.crx [KEY.pem]

Creates an RSA-2048 key with the openssl CLI if KEY.pem does not exist, zips EXT_DIR, signs
"CRX3 SignedData\\0" || len(signed_header_data) || signed_header_data || zip with
SHA256withRSA (PKCS#1 v1.5) and writes the CRX3 container. Prints the extension ID and writes
it next to the output as OUT.id.
"""
import hashlib
import io
import os
import struct
import subprocess
import sys
import tempfile
import zipfile


def varint(n):
    out = bytearray()
    while True:
        b = n & 0x7F
        n >>= 7
        if n:
            out.append(b | 0x80)
        else:
            out.append(b)
            return bytes(out)


def field(num, data):
    return varint(num << 3 | 2) + varint(len(data)) + data


def main():
    if len(sys.argv) < 3:
        sys.exit(__doc__)
    src, out = sys.argv[1], sys.argv[2]
    key = sys.argv[3] if len(sys.argv) > 3 else os.path.splitext(out)[0] + ".pem"
    if not os.path.exists(key):
        subprocess.run(["openssl", "genrsa", "-out", key, "2048"], check=True, capture_output=True)
    spki = subprocess.run(["openssl", "rsa", "-in", key, "-pubout", "-outform", "DER"], check=True, capture_output=True).stdout

    buf = io.BytesIO()
    with zipfile.ZipFile(buf, "w", zipfile.ZIP_DEFLATED) as z:
        for root, _, files in sorted(os.walk(src)):
            for f in sorted(files):
                path = os.path.join(root, f)
                z.write(path, os.path.relpath(path, src).replace(os.sep, "/"))
    archive = buf.getvalue()

    crx_id = hashlib.sha256(spki).digest()[:16]
    signed_header_data = field(1, crx_id)
    message = b"CRX3 SignedData\x00" + struct.pack("<I", len(signed_header_data)) + signed_header_data + archive
    with tempfile.NamedTemporaryFile(delete=False) as tmp:
        tmp.write(message)
    try:
        sig = subprocess.run(["openssl", "dgst", "-sha256", "-sign", key, tmp.name], check=True, capture_output=True).stdout
    finally:
        os.unlink(tmp.name)

    header = field(2, field(1, spki) + field(2, sig)) + field(10000, signed_header_data)
    with open(out, "wb") as f:
        f.write(b"Cr24" + struct.pack("<II", 3, len(header)) + header + archive)
    ext_id = "".join(chr(ord("a") + int(c, 16)) for c in crx_id.hex())
    with open(os.path.splitext(out)[0] + ".id", "w") as f:
        f.write(ext_id + "\n")
    print(ext_id)


if __name__ == "__main__":
    main()

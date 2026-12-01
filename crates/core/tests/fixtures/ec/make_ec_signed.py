"""Make the elliptic-curve signed PDFs used by tests/ec_signatures.rs.

Needs OpenSSL on the PATH and the Python packages pymupdf and pyHanko. Each run makes new keys,
so the files change but the tests do not. The keys are made for this and thrown away.

    python make_ec_signed.py
"""
import os, subprocess, tempfile
import pymupdf
from pyhanko.sign import signers
from pyhanko.pdf_utils.incremental_writer import IncrementalPdfFileWriter

HERE = os.path.dirname(os.path.abspath(__file__))
CASES = [  # file, OpenSSL key option, hash
    ("p256-sha256.pdf", ["-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:prime256v1"], "sha256"),
    ("p384-sha384.pdf", ["-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:secp384r1"], "sha384"),
    ("p521-sha512.pdf", ["-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:secp521r1"], "sha512"),
    ("ed25519.pdf", ["-newkey", "ed25519"], "sha512"),
]

def plain_pdf():
    doc = pymupdf.open()
    doc.new_page(width=595, height=842).insert_text((72, 100), "Signed with an elliptic-curve test key", fontsize=14)
    return doc.tobytes()

with tempfile.TemporaryDirectory() as tmp:
    env = dict(os.environ, MSYS_NO_PATHCONV="1")
    for name, keyopt, md in CASES:
        key, cert = os.path.join(tmp, "k.pem"), os.path.join(tmp, "c.pem")
        subj = "/CN=EC Test " + name.split(".")[0]
        subprocess.run(["openssl", "req", "-x509", *keyopt, "-nodes", "-keyout", key, "-out", cert,
                        "-days", "3650", "-subj", subj], check=True, capture_output=True, env=env)
        signer = signers.SimpleSigner.load(key, cert)
        src = os.path.join(tmp, "plain.pdf")
        open(src, "wb").write(plain_pdf())
        with open(src, "rb") as f, open(os.path.join(HERE, name), "wb") as out:
            signers.sign_pdf(IncrementalPdfFileWriter(f), signers.PdfSignatureMetadata(field_name="Sig1", md_algorithm=md),
                             signer=signer, output=out)
        print("made", name)

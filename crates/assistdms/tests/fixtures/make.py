#!/usr/bin/env python3
"""Regenerates the extraction test fixtures in this folder.

Needs poppler-utils (pdftoppm), libtiff-tools (tiffcp) and qpdf. Pages are small (4 x 3 in) to
keep the files small; scanned pages are rendered at 200 DPI.
"""
import os
import shutil
import struct
import subprocess
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
W, H = 288, 216  # points


def text_stream(lines):
    ops = ["BT /F1 18 Tf 24 170 Td 24 TL"]
    for line in lines:
        escaped = line.replace("\\", "\\\\").replace("(", "\\(").replace(")", "\\)")
        ops.append(f"({escaped}) Tj T*")
    ops.append("ET")
    return "\n".join(ops).encode()


def jpeg_size(data):
    i = 2
    while i < len(data):
        marker, length = data[i + 1], struct.unpack(">H", data[i + 2 : i + 4])[0]
        if marker in (0xC0, 0xC1, 0xC2):
            h, w = struct.unpack(">HH", data[i + 5 : i + 9])
            return w, h, data[i + 9]
        i += 2 + length
    raise ValueError("no SOF marker")


def write_pdf(path, pages):
    """pages: list of ("text", [lines]) or ("image", jpeg bytes)."""
    objects = []  # bytes of each object, 1-based ids

    def add(body):
        objects.append(body)
        return len(objects)

    font = add(b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>")
    pages_id = add(b"")  # placeholder
    kids = []
    for kind, content in pages:
        if kind == "text":
            stream = text_stream(content)
            resources = f"<< /Font << /F1 {font} 0 R >> >>".encode()
        else:
            w, h, components = jpeg_size(content)
            space = "/DeviceGray" if components == 1 else "/DeviceRGB"
            image = add(
                f"<< /Type /XObject /Subtype /Image /Width {w} /Height {h} /ColorSpace {space} "
                f"/BitsPerComponent 8 /Filter /DCTDecode /Length {len(content)} >>\nstream\n".encode()
                + content
                + b"\nendstream"
            )
            stream = f"q {W} 0 0 {H} 0 0 cm /Im0 Do Q".encode()
            resources = f"<< /XObject << /Im0 {image} 0 R >> >>".encode()
        contents = add(
            f"<< /Length {len(stream)} >>\nstream\n".encode() + stream + b"\nendstream"
        )
        kids.append(
            add(
                f"<< /Type /Page /Parent {pages_id} 0 R /MediaBox [0 0 {W} {H}] "
                f"/Contents {contents} 0 R /Resources ".encode()
                + resources
                + b" >>"
            )
        )
    objects[pages_id - 1] = (
        f"<< /Type /Pages /Kids [{' '.join(f'{k} 0 R' for k in kids)}] /Count {len(kids)} >>"
    ).encode()
    catalog = add(f"<< /Type /Catalog /Pages {pages_id} 0 R >>".encode())

    out = bytearray(b"%PDF-1.7\n")
    offsets = []
    for i, body in enumerate(objects, 1):
        offsets.append(len(out))
        out += f"{i} 0 obj\n".encode() + body + b"\nendobj\n"
    xref = len(out)
    out += f"xref\n0 {len(objects) + 1}\n0000000000 65535 f \n".encode()
    for off in offsets:
        out += f"{off:010d} 00000 n \n".encode()
    out += f"trailer\n<< /Size {len(objects) + 1} /Root {catalog} 0 R >>\nstartxref\n{xref}\n%%EOF\n".encode()
    with open(path, "wb") as f:
        f.write(out)


def render(lines, fmt, tmp):
    """Renders text lines to a raster file via a throwaway PDF; returns its path."""
    src = os.path.join(tmp, "src.pdf")
    write_pdf(src, [("text", lines)])
    base = os.path.join(tmp, "img")
    flag = {"jpeg": "-jpeg", "png": "-png", "tiff": "-tiff"}[fmt]
    extra = ["-tiffcompression", "lzw"] if fmt == "tiff" else []
    subprocess.run(["pdftoppm", "-r", "200", "-gray", "-singlefile", flag, *extra, src, base], check=True)
    ext = {"jpeg": "jpg", "png": "png", "tiff": "tif"}[fmt]
    return f"{base}.{ext}"


def read(path):
    with open(path, "rb") as f:
        return f.read()


def main():
    out = lambda name: os.path.join(HERE, name)
    with tempfile.TemporaryDirectory() as tmp:
        write_pdf(out("digital.pdf"), [("text", ["Invoice INV-2025/0042", "Heating oil delivery", "Total due 412.50 EUR"])])
        scan = read(render(["Prescription", "Amoxicillin 500 mg", "Take three times daily"], "jpeg", tmp))
        write_pdf(out("scanned.pdf"), [("image", scan)])
        water = read(render(["Water bill for March", "Customer 55107"], "jpeg", tmp))
        write_pdf(out("mixed.pdf"), [("text", ["Gas meter reading", "Meter number 04711", "Recorded in spring"]), ("image", water)])
        shutil.move(render(["Library card", "Number 99812", "Valid until 2027"], "jpeg", tmp), out("photo.jpg"))
        shutil.move(render(["Remember to renew", "the family passport", "before the summer"], "png", tmp), out("note.png"))
        first = render(["Insurance policy", "Household contents", "Policy holder copy"], "tiff", tmp)
        shutil.move(first, os.path.join(tmp, "p1.tif"))
        second = render(["Renewal notice", "Premium increase", "Effective next year"], "tiff", tmp)
        subprocess.run(["tiffcp", os.path.join(tmp, "p1.tif"), second, out("fax.tif")], check=True)
        with open(out("broken.pdf"), "wb") as f:
            f.write(b"%PDF-1.7\nthis is not a PDF body\n")
        write_pdf(os.path.join(tmp, "secret.pdf"), [("text", ["Bank statement", "Account ending 3141", "Confidential"])])
        subprocess.run(
            ["qpdf", "--encrypt", "--user-password=secret", "--owner-password=owner", "--bits=256", "--",
             os.path.join(tmp, "secret.pdf"), os.path.join(tmp, "locked.pdf")],
            check=True,
        )
        shutil.copyfile(os.path.join(tmp, "locked.pdf"), out("locked.pdf"))


if __name__ == "__main__":
    main()

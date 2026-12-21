"""Regenerate the PNGs and ICO from regulus.svg with Python 3 and rsvg-convert."""

from pathlib import Path
import struct
import subprocess


def main():
    directory = Path(__file__).resolve().parent
    source = directory / "regulus.svg"
    sizes = (16, 32, 48, 64, 128, 256)
    header = struct.pack("<HHH", 0, 1, len(sizes))
    entries = bytearray()
    images = bytearray()
    offset = len(header) + 16 * len(sizes)
    for size in sizes:
        png = subprocess.check_output(
            ["rsvg-convert", "--width", str(size), "--height", str(size), str(source)]
        )
        (directory / f"regulus-{size}.png").write_bytes(png)
        dimension = size % 256
        entries.extend(
            struct.pack("<BBBBHHII", dimension, dimension, 0, 0, 1, 32, len(png), offset)
        )
        images.extend(png)
        offset += len(png)
    (directory / "regulus.ico").write_bytes(header + entries + images)


if __name__ == "__main__":
    main()

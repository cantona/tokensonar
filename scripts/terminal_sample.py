# SPDX-FileCopyrightText: 2026 Su Kang Yin <paradyse@gmail.com>
# SPDX-License-Identifier: GPL-2.0-or-later
"""Draws the README's terminal sample, colours and all, as terminal.png.

    README_SAMPLE_OUT=/tmp/sample.txt \\
        cargo test readme_sample_in_colour -- --ignored
    python3 scripts/terminal_sample.py /tmp/sample.txt terminal.png

Only the codes the sample can hold are known: reset, bold, dim, reverse,
red, green and yellow. Any other code or escape stops the script.
"""
import re
import sys

from PIL import Image, ImageDraw, ImageFont

SCALE = 2
FONT_SIZE = 14 * SCALE
PAD = 16 * SCALE
BG = (29, 29, 32)
FG = (222, 222, 226)
DIM = (140, 140, 148)
COLOURS = {31: (237, 51, 59), 32: (51, 209, 122), 33: (246, 211, 45)}
FONTS = '/usr/share/fonts/truetype/dejavu/DejaVuSansMono{}.ttf'
CODE = re.compile(r'\x1b\[([0-9;]*)m')


def spans(line):
    """(text, bold, dim, reverse, colour) for each run of one style."""
    bold = dim = reverse = False
    colour = None
    pos = 0
    for m in CODE.finditer(line):
        if m.start() > pos:
            yield line[pos:m.start()], bold, dim, reverse, colour
        pos = m.end()
        for code in map(int, (m.group(1) or '0').split(';')):
            if code == 0:
                bold = dim = reverse = False
                colour = None
            elif code == 1:
                bold = True
            elif code == 2:
                dim = True
            elif code == 7:
                reverse = True
            elif code in COLOURS:
                colour = code
            else:
                sys.exit(f'unknown terminal code {code}')
    if pos < len(line):
        yield line[pos:], bold, dim, reverse, colour


def main():
    if len(sys.argv) != 3:
        sys.exit('usage: terminal_sample.py SAMPLE OUT.png')
    with open(sys.argv[1], encoding='utf-8') as f:
        sample = f.read().rstrip('\n')
    if not sample.strip():
        sys.exit(f'{sys.argv[1]} is empty')
    if '\x1b' in CODE.sub('', sample):
        sys.exit(f'{sys.argv[1]} holds an escape that is not a colour code')
    lines = sample.split('\n')
    regular = ImageFont.truetype(FONTS.format(''), FONT_SIZE)
    bold_font = ImageFont.truetype(FONTS.format('-Bold'), FONT_SIZE)
    cell = round(regular.getlength('M'))
    ascent, descent = regular.getmetrics()
    row = ascent + descent + 2 * SCALE
    columns = max(len(CODE.sub('', line)) for line in lines)
    img = Image.new('RGB', (2 * PAD + columns * cell, 2 * PAD + len(lines) * row), BG)
    draw = ImageDraw.Draw(img)
    for y, line in enumerate(lines):
        x = 0
        top = PAD + y * row
        for text, bold, dim, reverse, colour in spans(line):
            fg = COLOURS[colour] if colour else DIM if dim else FG
            left = PAD + x * cell
            if reverse:
                draw.rectangle((left, top, left + len(text) * cell - 1, top + row - 1), fill=fg)
                fg = BG
            font = bold_font if bold else regular
            # One character a cell, as in a terminal, whatever the font's own
            # advance for the block characters of the bars.
            for i, ch in enumerate(text):
                draw.text((left + i * cell, top + SCALE), ch, font=font, fill=fg)
            x += len(text)
    img.save(sys.argv[2], optimize=True)


main()

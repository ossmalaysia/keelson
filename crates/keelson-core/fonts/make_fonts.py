# Makes the built-in document font and the test CJK font; see README.md.
# usage: python3 make_fonts.py <fonts dir> <test font path> [source dir] [styles...]
import sys
from pathlib import Path
from fontTools.ttLib import TTFont
from fontTools import subset
from fontTools.fontBuilder import FontBuilder
from fontTools.pens.ttGlyphPen import TTGlyphPen
out = sys.argv[1]
fixt = sys.argv[2]
unicodes = list(range(0x20,0x7F)) + list(range(0xA0,0x180)) + [0x2010,0x2011,0x2012,0x2013,0x2014,0x2018,0x2019,0x201A,0x201C,0x201D,0x201E,0x2020,0x2021,0x2022,0x2026,0x2030,0x2039,0x203A,0x20AC,0x2122,0x2212,0x00D7,0x2191,0x2193,0x2713,0x2116]
source = Path(sys.argv[3]) if len(sys.argv) > 3 else Path("/usr/share/fonts/truetype/liberation")
for style in sys.argv[4:] or ["Regular", "Bold", "Italic", "BoldItalic"]:
    f = TTFont(source / f"LiberationSans-{style}.ttf")
    opts = subset.Options()
    opts.hinting = False
    opts.layout_features = ["kern"]
    opts.name_IDs = [0,1,2,3,4,5,6,13,14]
    opts.notdef_outline = True
    opts.drop_tables += ["DSIG","GSUB","GPOS","GDEF","gasp","FFTM","prep","fpgm","cvt "]
    s = subset.Subsetter(opts)
    s.populate(unicodes=unicodes)
    s.subset(f)
    # OFL: a modified version may not use the Reserved Font Names (Liberation, Arimo)
    name = f["name"]
    fam = "Keelson Sans"
    for rec in list(name.names):
        if rec.nameID in (1,4,6,16,3):
            pass
    name.setName(fam, 1, 3, 1, 0x409); name.setName(fam, 1, 1, 0, 0)
    subfamily = "Bold Italic" if style == "BoldItalic" else style
    name.setName(subfamily, 2, 3, 1, 0x409); name.setName(subfamily, 2, 1, 0, 0)
    full = f"{fam} {subfamily}" if style != "Regular" else fam
    name.setName(full, 4, 3, 1, 0x409); name.setName(full, 4, 1, 0, 0)
    ps = f"KeelsonSans-{style}"
    name.setName(ps, 6, 3, 1, 0x409); name.setName(ps, 6, 1, 0, 0)
    name.setName(f"Keelson Sans {style}; derived from Liberation Sans 2.x", 3, 3, 1, 0x409); name.setName(f"Keelson Sans {style}; derived from Liberation Sans 2.x", 3, 1, 0, 0)
    name.names = [r for r in name.names if r.nameID not in (16,17,18,21,22)]
    f.save(f"{out}/KeelsonSans-{style}.ttf")

# A tiny CJK test font made here (our own work: plain boxes), for tests only.
chars = "报价单"
fb = FontBuilder(1000, isTTF=True)
names = [".notdef", "space"] + [f"uni{ord(c):04X}" for c in chars]
fb.setupGlyphOrder(names)
fb.setupCharacterMap({0x20: "space", **{ord(c): f"uni{ord(c):04X}" for c in chars}})
def box(x0,y0,x1,y1, inner=None):
    p = TTGlyphPen(None)
    p.moveTo((x0,y0)); p.lineTo((x0,y1)); p.lineTo((x1,y1)); p.lineTo((x1,y0)); p.closePath()
    if inner:
        a,b,c,d = inner
        p.moveTo((a,b)); p.lineTo((c,b)); p.lineTo((c,d)); p.lineTo((a,d)); p.closePath()
    return p.glyph()
glyphs = {".notdef": box(50,0,450,700,(100,50,400,650)), "space": TTGlyphPen(None).glyph()}
for i,c in enumerate(chars):
    glyphs[f"uni{ord(c):04X}"] = box(80,-80,920,820,(180+i*100,20,820-i*50,720))
fb.setupGlyf(glyphs)
fb.setupHorizontalMetrics({n: (1000 if n.startswith("uni") else (500 if n==".notdef" else 300), 0) for n in names})
fb.setupHorizontalHeader(ascent=880, descent=-120)
fb.setupNameTable({"familyName": "Keelson Test CJK", "styleName": "Regular"})
fb.setupOS2(sTypoAscender=880, sTypoDescender=-120, usWinAscent=880, usWinDescent=120)
fb.setupPost()
if fixt != "-":
    fb.save(fixt)

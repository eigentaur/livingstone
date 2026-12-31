# Makes the browser build's fonts in crates/app/web/fonts from the upstream files:
# static Inter instances (the closest open font to the Mac's SF Pro, which may not
# be put on the web) and smaller Lilex and Noto Sans Symbols 2, all cut down to the
# characters the demo draws.
#
#   pip install fonttools
#   python3 tools/web-fonts.py DIR
#
# DIR holds Inter.ttf and Inter-Italic.ttf (google/fonts ofl/inter, the variable
# fonts renamed), Lilex.ttf (ofl/lilex) and NotoSansSymbols2.ttf (ofl/notosanssymbols2).
import sys
from fontTools.ttLib import TTFont
from fontTools.varLib.instancer import instantiateVariableFont
from fontTools import subset
src = sys.argv[1]
out = "crates/app/web/fonts"
# Latin, punctuation, currency, arrows, maths, technical and shapes: what the demo and UI draw.
TEXT = "U+0020-007E,U+00A0-024F,U+2000-206F,U+20A0-20CF,U+2100-214F,U+2190-21FF,U+2200-22FF,U+2300-23FF,U+2500-25FF,U+FB01-FB02,U+FFFD"
def sub(font, unicodes, path):
    opts = subset.Options(); opts.layout_features = ["*"]; opts.name_IDs = ["*"]; opts.notdef_outline = True; opts.hinting = False
    s = subset.Subsetter(opts); s.populate(unicodes=subset.parse_unicodes(unicodes)); s.subset(font); font.save(path)
def inst(path, wght, name, style, italic=False):
    f = TTFont(path); f = instantiateVariableFont(f, {"wght": wght, "opsz": 14}, updateFontNames=False)
    n = f["name"]
    for nid, val in [(1, "Inter"), (2, style), (4, f"Inter {style}" if style != "Regular" else "Inter"), (6, f"Inter-{name}"), (16, "Inter"), (17, style)]:
        n.setName(val, nid, 3, 1, 0x409)
    f["OS/2"].usWeightClass = wght
    sel = f["OS/2"].fsSelection & ~0b1100001
    f["OS/2"].fsSelection = sel | (1 if italic else 0) | (0 if italic or wght != 400 else 0b1000000)
    f["head"].macStyle = 2 if italic else 0
    sub(f, TEXT, f"{out}/Inter-{name}.ttf")
inst(f"{src}/Inter.ttf", 400, "Regular", "Regular")
inst(f"{src}/Inter.ttf", 500, "Medium", "Medium")
inst(f"{src}/Inter.ttf", 600, "SemiBold", "SemiBold")
inst(f"{src}/Inter-Italic.ttf", 400, "Italic", "Italic", italic=True)
sub(instantiateVariableFont(TTFont(f"{src}/Lilex.ttf"), {"wght": 400}), TEXT, f"{out}/Lilex.ttf")
sub(TTFont(f"{src}/NotoSansSymbols2.ttf"), "U+2190-21FF,U+2300-23FF,U+2500-25FF,U+2700-27BF,U+2B00-2BFF", f"{out}/NotoSansSymbols2.ttf")

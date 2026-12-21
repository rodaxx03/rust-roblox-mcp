"""Draws the README images from the numbers in docs/BENCHMARKS.md.

    python docs/charts.py      # writes the .svg files next to this script

Standard library only. Edit the tables below when the benchmarks are run again.
"""

import os

HERE = os.path.dirname(os.path.abspath(__file__))
FONT = "Segoe UI, Helvetica, Arial, sans-serif"
BG, FG, MUTED, TRACK = "#0d1117", "#f0f3f6", "#8b949e", "#161b22"
RUST, RUST_DIM, OFFICIAL = "#e05a3a", "#96463a", "#588aee"

# (label, rust ms, other ms, other label, rust label, ratio)
SPEED = [
    ("Run Luau (return 1)", 18, 77, "71-83 ms", "18 ms", "4.3x"),
    ("Read a part", 18, 48, "48 ms", "18 ms", "2.7x"),
    ("Hierarchy of Workspace", 17, 56, "48-65 ms", "17 ms", "3.3x"),
    ("Read a script", 17, 50, "50 ms", "17 ms", "2.9x"),
    ("Create 100 parts", 31, 82, "82 ms", "31 ms", "2.6x"),
]
SPEED_FOOT = [
    "Same Studio, same place, same MCP client. Official tools called through this server's proxy.",
    "Ryzen 5 5500U, Windows 11, Roblox Studio 0.751. Details: docs/BENCHMARKS.md.",
]

# (label, before, after, unit, before label, after label)
EFFICIENCY = [
    ("Idle Studio: CPU (% of one core)", 95, 0, "%", "56-134 %", "0 %"),
    ("Idle Studio: RAM in use", 2182, 36, "MB", "2,182 MB", "36 MB"),
    ("Agent load, one call / 3 s: CPU", 60, 8.9, "%", "60 %", "8.9 %"),
    ("Agent load, one call / 3 s: RAM in use", 2066, 509, "MB", "2,066 MB", "509 MB"),
    ("Agent load, one call / 3 s: latency (median)", 32, 34, "ms", "32 ms", "34 ms"),
]
EFF_FOOT = [
    "Hidden background Studio, 5000-part place. Suspended 0.25 s after the last call, resumed in ms.",
    "No Studio setting is changed while it works. Details and scripts: docs/BENCHMARKS.md.",
]


def esc(t):
    return t.replace("&", "&amp;").replace("<", "&lt;").replace(">", "&gt;")


def text(x, y, s, size, fill, weight="normal", anchor="start"):
    return f'<text x="{x}" y="{y}" font-family="{FONT}" font-size="{size}" font-weight="{weight}" fill="{fill}" text-anchor="{anchor}">{esc(s)}</text>'


def bars(title, subtitle, rows, legend, foot, scale_of, out):
    w, pitch, top = 880, 84, 150
    h = top + pitch * len(rows) + 30 + 20 * len(foot)
    x0, bar_max = 40, 560
    parts = [f'<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="{h}" viewBox="0 0 {w} {h}">',
             f'<rect width="{w}" height="{h}" rx="12" fill="{BG}"/>',
             text(x0, 52, title, 28, FG, "bold"), text(x0, 84, subtitle, 16, MUTED)]
    lx = x0  # legend on its own line, under the subtitle
    for name, color in legend:
        parts.append(f'<rect x="{lx}" y="104" width="12" height="12" rx="2" fill="{color}"/>')
        parts.append(text(lx + 18, 115, name, 14, MUTED))
        lx += 18 + len(name) * 8 + 28
    for i, row in enumerate(rows):
        y = top + i * pitch
        label, a, b, la, lb, extra = scale_of(row)
        top_v = max(a[0], b[0]) or 1
        parts.append(text(x0, y, label, 17, FG, "600"))
        for j, (v, color, lab) in enumerate([(b[0], b[1], lb), (a[0], a[1], la)]):
            by = y + 10 + j * 24
            parts.append(f'<rect x="{x0}" y="{by}" width="{bar_max}" height="18" rx="4" fill="{TRACK}"/>')
            bw = max(3, bar_max * v / top_v) if v > 0 else 3
            parts.append(f'<rect x="{x0}" y="{by}" width="{bw:.1f}" height="18" rx="4" fill="{color}"/>')
            parts.append(text(x0 + bar_max + 12, by + 14, lab, 14, MUTED if j == 0 else FG))
        if extra:
            parts.append(text(w - 40, y + 38, extra, 26, RUST, "bold", "end"))
    fy = top + pitch * len(rows) + 16
    for k, line in enumerate(foot):
        parts.append(text(x0, fy + 20 * k, line, 13, MUTED))
    parts.append("</svg>")
    with open(os.path.join(HERE, out), "w", encoding="utf-8", newline="\n") as f:
        f.write("\n".join(parts) + "\n")


def speed():
    def row(r):
        label, rust, other, lo, lr, ratio = r
        return label, (rust, RUST), (other, OFFICIAL), lr, lo, ratio
    bars("Same Studio, same calls", "Milliseconds per call over MCP. Shorter is faster.",
         SPEED, [("official Studio MCP", OFFICIAL), ("rust-roblox-mcp", RUST)], SPEED_FOOT, row, "speed.svg")


def efficiency():
    def row(r):
        label, before, after, unit, lb, la = r
        saving = "" if unit == "ms" else (f"-{round(100 * (1 - after / before))} %" if before else "")
        return label, (after, RUST), (before, RUST_DIM), la, lb, saving
    bars("Studio only runs when it is needed", "Background Studio: always running vs suspended between calls.",
         EFFICIENCY, [("always running", RUST_DIM), ("suspended between calls", RUST)], EFF_FOOT, row, "efficiency.svg")


def wordmark(out, fg, sub, tile, edge):
    """The logo (docs/logo.png, white with orange accents) on a dark tile, so it
    reads on light and dark backgrounds alike, then the name."""
    import base64
    with open(os.path.join(HERE, "logo.png"), "rb") as f:
        logo = base64.b64encode(f.read()).decode("ascii")
    w, h = 760, 160
    s = [f'<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="{h}" viewBox="0 0 {w} {h}">',
         f'<rect x="10" y="10" width="140" height="140" rx="28" fill="{tile}" stroke="{edge}" stroke-width="2"/>',
         f'<image x="18" y="18" width="124" height="124" href="data:image/png;base64,{logo}"/>',
         text(178, 92, "rust-roblox-mcp", 60, fg, "bold"),
         text(181, 130, "Roblox Studio MCP, in Rust", 22, sub),
         "</svg>"]
    with open(os.path.join(HERE, out), "w", encoding="utf-8", newline="\n") as f:
        f.write("\n".join(s) + "\n")


if __name__ == "__main__":
    speed()
    efficiency()
    wordmark("wordmark.svg", FG, MUTED, "#161b22", "#30363d")
    wordmark("wordmark-light.svg", "#1f2328", "#59636e", "#0d1117", "#0d1117")
    print("wrote speed.svg, efficiency.svg, wordmark.svg, wordmark-light.svg")

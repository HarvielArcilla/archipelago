"""Draws the figures in this folder: python3 figures.py"""

STYLE = """<style>
svg { --bg: #ffffff; --ink: #191919; --soft: #666666; --line: #c9c9c9; --box: #f5f5f5;
  --blue: #257de0; --orange: #f47230; --aqua: #00b894; }
@media (prefers-color-scheme: dark) { svg { --bg: #191919; --ink: #efefef; --soft: #9c9c9c;
  --line: #4a4a4a; --box: #242424; --blue: #338ced; --orange: #e76624; --aqua: #00a888; } }
text { font: 15px system-ui, -apple-system, "Segoe UI", Roboto, "Liberation Sans", sans-serif; fill: var(--ink); }
.b { font-weight: 600; } .s { fill: var(--soft); font-size: 14px; } .m { text-anchor: middle; } .e { text-anchor: end; }
</style>"""


def save(name, width, height, title, body):
    with open(name, "w") as f:
        f.write(
            f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {width} {height}" role="img" '
            f'aria-label="{title}">\n<title>{title}</title>\n{STYLE}\n'
            f'<rect width="{width}" height="{height}" rx="10" fill="var(--bg)"/>\n{body}\n</svg>\n'
        )


def text(x, y, s, cls=""):
    return f'<text x="{x}" y="{y}" class="{cls}">{s}</text>\n'


def line(a, b, color="var(--soft)", width=2, dash=""):
    dash = f' stroke-dasharray="{dash}"' if dash else ""
    return (f'<line x1="{a[0]}" y1="{a[1]}" x2="{b[0]}" y2="{b[1]}" stroke="{color}" '
            f'stroke-width="{width}" stroke-linecap="round"{dash}/>\n')


def dot(p, color="var(--blue)", r=8):
    return f'<circle cx="{p[0]}" cy="{p[1]}" r="{r}" fill="{color}" stroke="var(--bg)" stroke-width="2"/>\n'


def blob(points, color):
    """A soft shape around some points."""
    path = " ".join(f"{x},{y}" for x, y in points)
    return (f'<polygon points="{path}" fill="{color}" stroke="{color}" stroke-width="44" '
            f'stroke-linejoin="round" opacity="0.13"/>\n')


def box(x, y, w, h, title, lines, accent="var(--line)"):
    out = (f'<rect x="{x}" y="{y}" width="{w}" height="{h}" rx="8" fill="var(--box)" '
           f'stroke="{accent}" stroke-width="1.5"/>\n')
    out += text(x + w / 2, y + 26, title, "b m")
    for i, s in enumerate(lines):
        out += text(x + w / 2, y + 48 + 19 * i, s, "s m")
    return out


def arrow(a, b, color="var(--soft)", width=2):
    (x1, y1), (x2, y2) = a, b
    n = ((x2 - x1) ** 2 + (y2 - y1) ** 2) ** 0.5
    ux, uy = (x2 - x1) / n, (y2 - y1) / n
    back = (x2 - 11 * ux, y2 - 11 * uy)
    left = (back[0] - 5.5 * uy, back[1] + 5.5 * ux)
    right = (back[0] + 5.5 * uy, back[1] - 5.5 * ux)
    points = " ".join(f"{x:.1f},{y:.1f}" for x, y in [(x2, y2), left, right])
    return line(a, back, color, width) + f'<polygon points="{points}" fill="{color}"/>\n'


def idea():
    at = [(40, 0), (110, 5), (75, 60), (130, 75), (60, 125), (125, 135)]
    links = [(0, 1), (0, 2), (1, 2), (2, 3), (2, 4), (4, 5)]
    body = ""
    panels = [
        ("Links are renewed", "one island of 6", set()),
        ("One link runs out", "still one island", {(1, 2)}),
        ("Another runs out", "two islands: 4 and 2", {(1, 2), (2, 4)}),
    ]
    for i, (title, below, gone) in enumerate(panels):
        x0, y0 = 22 + 206 * i, 76
        p = [(x + x0, y + y0) for x, y in at]
        body += text(x0 + 88, 34, title, "b m")
        # In the second panel, the link 3-5 is not there, so 2-4 is the only way.
        if (2, 4) in gone:
            body += blob([p[0], p[1], p[3], p[2]], "var(--blue)") + blob([p[4], p[5]], "var(--orange)")
        else:
            body += blob([p[0], p[1], p[3], p[5], p[4], p[2]], "var(--blue)")
        for a, b in links:
            if (a, b) in gone:
                body += line(p[a], p[b], "var(--line)", 2, "3 6")
            else:
                body += line(p[a], p[b])
        for k, q in enumerate(p):
            body += dot(q, "var(--orange)" if (2, 4) in gone and k > 3 else "var(--blue)")
        body += text(x0 + 88, 262, below, "s m")
    save("idea.svg", 640, 284, "Links that run out break an island only when no other link holds it together", body)


def expiry():
    base = [(0, 0), (52, 0), (104, 0), (156, 0), (0, 62), (52, 62), (104, 62), (156, 62)]
    tree = [(0, 1), (1, 2), (2, 3), (0, 4), (1, 5), (2, 6), (3, 7)]
    spare = [(4, 5), (5, 6), (6, 7)]
    dying = {(4, 5), (1, 2), (2, 3)}
    steps = [
        ("1. Three links are due", "Orange links run out together."),
        ("2. Spares go first", "No island can change by that."),
        ("3. Then the trees are cut", "Three pieces are left."),
        ("4. The smallest look for a way out", "The largest never has to."),
    ]
    body = ""
    for i, (title, below) in enumerate(steps):
        x0, y0 = 66 + 312 * (i % 2), 66 + 176 * (i // 2)
        p = [(x + x0, y + y0) for x, y in base]
        body += text(x0 - 40, y0 - 32, title, "b")
        if i >= 2:
            if i == 3:
                body += blob([p[0], p[3], p[7], p[4]], "var(--blue)")
            else:
                body += blob([p[0], p[1], p[5], p[4]], "var(--blue)")
                body += blob([p[2], p[6]], "var(--orange)") + blob([p[3], p[7]], "var(--orange)")
        for e in tree + spare:
            gone = e in dying and (i >= 2 or (i == 1 and e in spare))
            if gone:
                continue
            mended = i == 3 and e in [(5, 6), (6, 7)]
            color = "var(--orange)" if e in dying else "var(--aqua)" if mended else "var(--soft)"
            thin = e in spare and not mended
            body += line(p[e[0]], p[e[1]], color, 2 if thin else 4, "2 6" if thin else "")
        body += "".join(dot(q) for q in p)
        body += text(x0 - 40, y0 + 104, below, "s")
    y = 392
    body += line((30, y), (62, y), "var(--soft)", 4) + text(72, y + 5, "holds an island together", "s")
    body += line((262, y), (294, y), "var(--soft)", 2, "2 6") + text(304, y + 5, "spare", "s")
    body += line((372, y), (404, y), "var(--aqua)", 4) + text(414, y + 5, "spare that takes over", "s")
    save("expiry.svg", 640, 418, "Links that expire together are removed in four steps", body)


def followers():
    body = box(20, 100, 150, 86, "Your services", ["link, renew, ask"])
    body += box(250, 86, 160, 114, "Leader", ["islands in memory", "log on disk", "takes all changes"], "var(--blue)")
    body += box(470, 24, 150, 94, "Follower", ["same islands,", "same ids"])
    body += box(470, 170, 150, 94, "Follower", ["can take over", "if the leader dies"])
    body += arrow((170, 143), (248, 143), "var(--blue)", 3)
    body += arrow((410, 122), (468, 84)) + arrow((410, 164), (468, 204))
    body += text(330, 232, "the log, byte for byte", "s m")
    body += text(20, 292, "Followers answer questions too. With --confirm 1, a change counts only", "s")
    body += text(20, 312, "once a follower has saved it.", "s")
    save("followers.svg", 640, 330, "A leader sends its log to followers, which are exact copies", body)


def shards():
    body = ""
    for i in range(3):
        x = 20 + 210 * i
        body += box(x, 84, 180, 92, f"Shard {i}", ["its own links", "and deadlines"])
        body += arrow((x + 62, 40), (x + 62, 82), "var(--blue)", 7)
        body += arrow((x + 90, 176), (270 + 50 * i, 256), "var(--orange)", 2)
    body += text(90, 26, "Links and renewals: most of the traffic", "s")
    body += box(210, 258, 220, 92, "Coordinator", ["the islands of the whole,", "counters, changes"], "var(--orange)")
    body += text(20, 226, "Only links that hold an", "s") + text(20, 245, "island together", "s")
    body += arrow((560, 304), (432, 304), "var(--blue)", 2)
    body += text(500, 330, "questions", "s")
    save("shards.svg", 640, 370, "Shards keep renewals to themselves and tell the coordinator only what holds islands together", body)


def compare():
    """Archipelago against the best other system in each task, from
    bench/RESULTS.txt. Above 1, Archipelago is that many times as good."""
    rows = [
        ("First answer after a site goes dark", "Redis", 121.0 / 20.4),
        ("Steps between two people", "FalkorDB", 984 / 203),
        ("Ask about a group of 50,000", "PostgreSQL, labels", 63.7 / 37.2),
        ("Links of links", "Redis", 317 / 245),
        ("Is there a link between these two?", "Redis", 34 / 36),
        ("New link, safely on disk", "Redis", 182 / 193),
        ("List 20 direct links", "Redis", 47 / 54),
        ("Memory, links that expire", "Redis", 77 / 109),
        ("Small groups, inside one program", "labels by number", 1864525 / 2937311),
        ("Load 500,000 links", "PostgreSQL", 0.6 / 1.2),
        ("Memory, links that never expire", "Redis", 16 / 45),
    ]
    from math import log2
    middle, unit, top, step = 446, 48, 92, 42
    bottom = top + step * len(rows)
    body = text(20, 32, "Where Archipelago wins and where it loses", "b")
    body += text(20, 54, "Against the best other system in each task, one client, one 2-core machine", "s")
    for k in (-2, -1, 1, 2):
        x = middle + unit * k
        body += line((x, top - 12), (x, bottom - 8), "var(--line)", 1)
        body += text(x, bottom + 12, f"{2 ** abs(k)}x", "s m")
    for i, (task, rival, ratio) in enumerate(rows):
        y = top + step * i
        body += text(20, y + 5, task) + text(20, y + 22, f"best other: {rival}", "s")
        better, long = ratio >= 1, abs(log2(ratio)) * unit
        x = middle if better else middle - long
        color = "var(--blue)" if better else "var(--orange)"
        # Rounded at the end, square at the middle.
        body += f'<rect x="{x:.1f}" y="{y - 6}" width="{long:.1f}" height="20" rx="{min(4, long / 2):.1f}" fill="{color}"/>\n'
        if long > 8:
            inner = middle if better else middle - 6
            body += f'<rect x="{inner}" y="{y - 6}" width="6" height="20" fill="{color}"/>\n'
        value = f"{max(ratio, 1 / ratio):.1f}x"
        edge = middle + long + 7 if better else middle - long - 7
        body += text(f"{edge:.1f}", y + 9, value, "" if better else "e")
    body += line((middle, top - 16), (middle, bottom - 4), "var(--soft)", 1.5)
    body += text(middle, bottom + 12, "same", "s m")
    y = bottom + 40
    body += f'<rect x="20" y="{y - 11}" width="12" height="12" rx="2" fill="var(--blue)"/>\n' + text(40, y, "Archipelago is this many times better", "s")
    body += f'<rect x="330" y="{y - 11}" width="12" height="12" rx="2" fill="var(--orange)"/>\n' + text(350, y, "this many times worse", "s")
    save("compare.svg", 640, y + 20, "Archipelago is up to 5.9 times better and up to 2.8 times worse than the best other system", body)


if __name__ == "__main__":
    idea()
    expiry()
    followers()
    shards()
    compare()

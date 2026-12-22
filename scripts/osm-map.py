#!/usr/bin/env python3
"""Build src/map_osm.txt.gz, the roads, water and places of the store map, from OpenStreetMap.

    python3 scripts/osm-map.py [DOWNLOAD_DIR]

Downloads the Netherlands' motorways, trunk, primary, secondary and tertiary roads, rivers, shipping canals, named lakes and
cities, towns and villages from the Overpass API (once: answers are kept in DOWNLOAD_DIR, by default
./osm-download), simplifies the lines to about 10-20 m and writes them delta-encoded and gzipped.

The data is © OpenStreetMap contributors and available under the Open Database License (ODbL 1.0),
https://www.openstreetmap.org/copyright. The output file is a derived database under that same license.

Output: one feature a line, tab-separated:
    R  <m|t|p|s|q> <label>  x,y dx,dy ...    a road: motorway, trunk, primary, secondary, tertiary; labelled
                                             with its number (A2, N201) or, for secondary and tertiary roads
                                             without one, its street name
    W  <r|c|l>     <name>   x,y dx,dy ...    water: river, canal, lake outline
    P  <c|t|v>     <name>   x,y              a place: city, town, village; biggest first, so the map labels
                                             the places that matter most first
with coordinates as longitude, latitude in 1/100000 degree, each point after the first relative to the one
before.
"""
import gzip, json, math, os, sys, time, urllib.parse, urllib.request

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
OUT = os.path.join(ROOT, 'src', 'map_osm.txt.gz')
DIR = sys.argv[1] if len(sys.argv) > 1 else os.path.join(os.getcwd(), 'osm-download')
API = ['https://overpass-api.de/api/interpreter', 'https://overpass.private.coffee/api/interpreter']
NL = 'area["ISO3166-1"="NL"][admin_level=2]->.nl;'
QUERIES = {
    'motorway': f'[out:json][timeout:400];{NL}way["highway"~"^(motorway|trunk)$"](area.nl);out tags geom;',
    'primary': f'[out:json][timeout:400];{NL}way["highway"="primary"](area.nl);out tags geom;',
    'secondary': f'[out:json][timeout:900][maxsize:2000000000];{NL}way["highway"="secondary"](area.nl);out tags geom;',
    'tertiary': f'[out:json][timeout:900][maxsize:2000000000];{NL}way["highway"="tertiary"](area.nl);out tags geom;',
    'water': f'[out:json][timeout:400];{NL}(way["waterway"="river"](area.nl);way["waterway"="canal"]["CEMT"](area.nl);'
             f'way["natural"="water"]["water"~"^(lake|reservoir)$"]["name"](area.nl);'
             f'relation["natural"="water"]["water"~"^(lake|reservoir)$"]["name"](area.nl););out tags geom;',
    'places': f'[out:json][timeout:200];{NL}node["place"~"^(city|town|village)$"]["name"](area.nl);out;',
}
# simplification tolerance in degrees (~1e-4 is 7-11 m)
TOLERANCE = {'m': 1.5e-4, 't': 1.5e-4, 'p': 2e-4, 's': 1e-4, 'q': 1e-4, 'r': 2e-4, 'c': 2e-4, 'l': 2e-4}
MIN_LAKE_KM2 = 0.4
# the European Netherlands (the country's area in OSM includes the Caribbean islands, which the map doesn't show)
BOX = (3.0, 50.6, 7.4, 53.8)


def in_box(x, y):
    return BOX[0] <= x <= BOX[2] and BOX[1] <= y <= BOX[3]


def download(name):
    path = os.path.join(DIR, name + '.json')
    if os.path.exists(path):
        return json.load(open(path))
    os.makedirs(DIR, exist_ok=True)
    wait = 20
    for _ in range(6):
        for api in API:
            req = urllib.request.Request(api, urllib.parse.urlencode({'data': QUERIES[name]}).encode(),
                                         {'User-Agent': 'ah-cli-mapdata/1.0'})
            try:
                body = urllib.request.urlopen(req, timeout=600).read()
                if body.lstrip().startswith(b'{'):
                    open(path, 'wb').write(body)
                    return json.loads(body)
            except Exception as e:
                print(f'  {api}: {e}', file=sys.stderr)
        print(f'  {name}: server busy, retrying in {wait}s', file=sys.stderr)
        time.sleep(wait)
        wait *= 2
    sys.exit(f'Could not download {name}')


def simplify(pts, tol):
    """Douglas-Peucker, iteratively (long rivers would be too deep for recursion)."""
    if len(pts) < 3:
        return pts
    keep = [False] * len(pts)
    keep[0] = keep[-1] = True
    stack = [(0, len(pts) - 1)]
    while stack:
        a, b = stack.pop()
        (x0, y0), (x1, y1) = pts[a], pts[b]
        dx, dy = x1 - x0, y1 - y0
        n = math.hypot(dx, dy)
        best, bi = -1.0, -1
        for i in range(a + 1, b):
            x, y = pts[i]
            d = abs(dy * x - dx * y + x1 * y0 - y1 * x0) / n if n else math.hypot(x - x0, y - y0)
            if d > best:
                best, bi = d, i
        if bi >= 0 and best > tol:
            keep[bi] = True
            stack += [(a, bi), (bi, b)]
    return [p for p, k in zip(pts, keep) if k]


def merge(lines):
    """Join lines of the same kind and label that meet end to start (OSM splits roads into many ways)."""
    out = []
    by_key = {}
    for key, pts in lines:
        by_key.setdefault(key, []).append(list(pts))
    for key, group in by_key.items():
        starts = {}
        for i, pts in enumerate(group):
            starts.setdefault(pts[0], []).append(i)
        used = [False] * len(group)
        # begin chains at lines nothing ends into, then pick up the rest (loops)
        ends = {pts[-1] for pts in group}
        order = [i for i, p in enumerate(group) if p[0] not in ends] + list(range(len(group)))
        for i in order:
            if used[i]:
                continue
            used[i] = True
            chain = group[i][:]
            while True:
                nxt = next((j for j in starts.get(chain[-1], []) if not used[j]), None)
                if nxt is None:
                    break
                used[nxt] = True
                chain += group[nxt][1:]
            out.append((key, chain))
    return out


def geometry(el):
    return [(g['lon'], g['lat']) for g in el.get('geometry', []) if g]


def area_km2(pts):
    if len(pts) < 3:
        return 0.0
    lat0 = math.radians(sum(p[1] for p in pts) / len(pts))
    kx, ky = 111.32 * math.cos(lat0), 110.57
    s = 0.0
    for (x0, y0), (x1, y1) in zip(pts, pts[1:] + pts[:1]):
        s += (x0 * kx) * (y1 * ky) - (x1 * kx) * (y0 * ky)
    return abs(s) / 2


def main():
    lines = []  # ((kind, class, label), points)
    for name, kinds in (('motorway', {'motorway': 'm', 'trunk': 't'}), ('primary', {'primary': 'p'}),
                        ('secondary', {'secondary': 's'}), ('tertiary', {'tertiary': 'q'})):
        for el in download(name)['elements']:
            tags = el.get('tags', {})
            cls = kinds.get(tags.get('highway'))
            ref = tags.get('ref', '').split(';')[0].replace(' ', '')
            if cls in ('s', 'q') and not ref[:1] in ('A', 'N', 'S'):
                ref = tags.get('name', '').replace('\t', ' ')  # a town's road: its street name
            if cls and len(el.get('geometry', [])) > 1:
                lines.append((('R', cls, ref), geometry(el)))
    for el in download('water')['elements']:
        tags = el.get('tags', {})
        label = tags.get('name', '').replace('\t', ' ')
        if tags.get('waterway') == 'river':
            lines.append((('W', 'r', label), geometry(el)))
        elif tags.get('waterway') == 'canal':
            lines.append((('W', 'c', label), geometry(el)))
        elif el['type'] == 'way':
            pts = geometry(el)
            if area_km2(pts) >= MIN_LAKE_KM2:
                lines.append((('W', 'l', label), pts))
        else:  # a lake made of several ways: its outer ring, when it's big enough
            outer = [[(g['lon'], g['lat']) for g in m.get('geometry', []) if g]
                     for m in el.get('members', []) if m.get('role') == 'outer' and m.get('geometry')]
            if area_km2(merge_ring(outer)) >= MIN_LAKE_KM2:
                lines += [(('W', 'l', label), pts) for pts in outer]
    lines = merge([(k, pts) for k, pts in lines if any(in_box(x, y) for x, y in pts)])

    q = lambda v: round(v * 1e5)
    rows, points = [], 0
    for (kind, cls, label), pts in lines:
        pts = simplify(pts, TOLERANCE[cls])
        ints = [(q(x), q(y)) for x, y in pts]
        ints = [p for i, p in enumerate(ints) if i == 0 or p != ints[i - 1]]
        if len(ints) < 2:
            continue
        points += len(ints)
        coords = [f'{ints[0][0]},{ints[0][1]}'] + [f'{x - px},{y - py}' for (px, py), (x, y) in zip(ints, ints[1:])]
        rows.append(f'{kind}\t{cls}\t{label}\t{" ".join(coords)}')
    def population(tags):
        try:
            return int(tags.get('population', '0').replace('.', '').replace(' ', ''))
        except ValueError:
            return 0
    rank = {'city': 0, 'town': 1, 'village': 2}
    nodes = sorted((el for el in download('places')['elements'] if in_box(el['lon'], el['lat'])), key=lambda el: (rank[el['tags']['place']], -population(el['tags']), el['tags']['name']))
    place_rows = [f'P\t{el["tags"]["place"][0]}\t{el["tags"]["name"].replace(chr(9), " ")}\t{q(el["lon"])},{q(el["lat"])}' for el in nodes]
    places = len(place_rows)
    header = ('# Roads, water and places of the Netherlands for the ah-cli store map.\n'
              '# (c) OpenStreetMap contributors, https://www.openstreetmap.org/copyright\n'
              '# Available under the Open Database License (ODbL 1.0): https://opendatacommons.org/licenses/odbl/1-0/\n'
              '# Made by scripts/osm-map.py from an Overpass API extract; format described there.\n')
    data = (header + '\n'.join(sorted(rows) + place_rows) + '\n').encode()
    with gzip.GzipFile(OUT, 'wb', compresslevel=9, mtime=0) as f:
        f.write(data)
    print(f'{len(rows) - places} lines, {points} points, {places} places: '
          f'{len(data) // 1024} KB, {os.path.getsize(OUT) // 1024} KB gzipped -> {OUT}')


def merge_ring(parts):
    """The points of a ring made of several ways, joined where they meet (for its area)."""
    if not parts:
        return []
    ring, rest = parts[0][:], [p[:] for p in parts[1:]]
    while rest:
        for i, p in enumerate(rest):
            if p[0] == ring[-1]:
                ring += p[1:]
            elif p[-1] == ring[-1]:
                ring += p[::-1][1:]
            else:
                continue
            rest.pop(i)
            break
        else:
            break  # not one ring: the area of what joined is enough to judge size
    return ring


if __name__ == '__main__':
    main()

"""Подготовить локальную SQLite из doors.xml для Interlude, не изменяя исходник."""
import argparse
import hashlib
import pathlib
import sqlite3
import tempfile
import xml.etree.ElementTree as ET


def convert(source, output, revision):
    data = source.read_bytes()
    doors = ET.fromstring(data).findall("door")
    if not doors:
        raise ValueError("Нет дверей в исходном файле")
    output.parent.mkdir(exist_ok=True, parents=True)
    with tempfile.TemporaryDirectory(dir=output.parent) as temp:
        path = pathlib.Path(temp) / output.name
        db = sqlite3.connect(path)
        try:
            db.executescript("""
                PRAGMA page_size=1024;
                PRAGMA application_id=1162434386;
                PRAGMA user_version=1;
                CREATE TABLE metadata(chronicle TEXT NOT NULL, source TEXT NOT NULL, sha256 TEXT NOT NULL);
                CREATE TABLE doors(id INTEGER PRIMARY KEY, kind TEXT NOT NULL, height INTEGER NOT NULL,
                    x0 INTEGER, y0 INTEGER, z0 INTEGER, x1 INTEGER, y1 INTEGER, z1 INTEGER,
                    x2 INTEGER, y2 INTEGER, z2 INTEGER, x3 INTEGER, y3 INTEGER, z3 INTEGER);
                CREATE TABLE sectors(x INTEGER, y INTEGER, door INTEGER REFERENCES doors(id),
                    PRIMARY KEY(x,y,door)) WITHOUT ROWID;
            """)
            db.execute("INSERT INTO metadata VALUES('Interlude',?,?)", (revision, hashlib.sha256(data).hexdigest()))
            for door in doors:
                identifier = int(door.attrib["id"])
                kind = door.attrib["type"]
                height = int(door.find("stats").attrib["height"])
                points = [tuple(int(p.attrib[k]) for k in "xyz") for p in door.findall("coordinates/loc")]
                if len(points) != 4 or kind not in ("DOOR", "WALL") or not 0 < height <= 32768:
                    raise ValueError(f"Некорректная геометрия {identifier}")
                db.execute("INSERT INTO doors VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
                           (identifier, kind, height, *sum(points, ())))
                xs, ys, _ = zip(*points)
                if max(xs) - min(xs) > 8192 or max(ys) - min(ys) > 8192:
                    raise ValueError(f"Слишком большой объект {identifier}")
                for x in range(min(xs) // 4096, max(xs) // 4096 + 1):
                    for y in range(min(ys) // 4096, max(ys) // 4096 + 1):
                        db.execute("INSERT INTO sectors VALUES(?,?,?)", (x, y, identifier))
            db.commit()
            if db.execute("PRAGMA integrity_check").fetchone() != ("ok",):
                raise ValueError("Ошибка целостности справочника")
        finally:
            db.close()
        path.replace(output)
    print(f"{output}: {len(doors)} объектов, {output.stat().st_size} байт")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=pathlib.Path)
    parser.add_argument("directory", type=pathlib.Path)
    parser.add_argument("--revision", required=True)
    args = parser.parse_args()
    convert(args.source, args.directory / "interlude.world.db", args.revision)

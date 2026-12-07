#!/bin/bash
# Asks MySQL 8.4, MariaDB 11 and SQL Server 2022, each in a throwaway container, for the order of
# the letters of U+0000 to U+06FF, U+10A0 to U+10FF, U+1E00 to U+1EFF and U+A720 to U+A7FF
# (Latin, Greek, Cyrillic, Armenian, Hebrew, Arabic, Georgian; every character of a letter
# category in Python's Unicode data) under each collation Local copies, and writes letters.tsv:
# a line per letter, its code point and its dense rank under each collation (equal letters share
# a rank). Then it asks which small letters each collation takes for two small letters of the
# same set (`æ` is `ae`), and writes expansions.tsv: a line per such letter, its code point and,
# under each collation, the least pair it equals (`97+101`) or `-`. Letters a collation ignores
# (`ـ`, which any letter equals with) are left out of the pairs. Then it asks for the order of
# `a` with each combining mark Local takes for an accent under the accent-sensitive collations,
# and writes marks.tsv: a line per mark and its rank (`a` alone is 0 and has the first). make.py
# writes the tables from the three. Last it asks for the order of some words that tell whether those letters and the accents
# of each letter sort as there (`æb` and `az`, `её` and `ёе`), and writes words.tsv: a line per
# word, in hexadecimal UTF-8, and its rank under each collation; the tests count the pairs of
# letters and of words Local orders otherwise. Needs Docker and python3; takes about five
# minutes.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
work="$(mktemp -d)"
my=kvero-test-letters-mysql
maria=kvero-test-letters-mariadb
ms=kvero-test-letters-mssql
password='Throwaway_Pw1'
cleanup() {
  docker rm -f "$my" "$maria" "$ms" >/dev/null 2>&1 || true
  rm -rf "$work"
}
trap cleanup EXIT

docker run -d --name "$my" -e MYSQL_ROOT_PASSWORD="$password" mysql:8.4 >/dev/null
docker run -d --name "$maria" -e MARIADB_ROOT_PASSWORD="$password" mariadb:11 >/dev/null
docker run -d --name "$ms" -e ACCEPT_EULA=Y -e MSSQL_SA_PASSWORD="$password" mcr.microsoft.com/mssql/server:2022-latest >/dev/null

python3 - "$work" <<'EOF'
import sys, unicodedata
work = sys.argv[1]
cps = [c for lo, hi in [(0, 0x700), (0x10A0, 0x1100), (0x1E00, 0x1F00), (0xA720, 0xA800)] for c in range(lo, hi) if unicodedata.category(chr(c))[0] == 'L']
values = ','.join(f'({c})' for c in cps)
small = ','.join(str(c) for c in cps if chr(c).lower() == chr(c))
open(f'{work}/letters.txt', 'w').write('\n'.join(map(str, cps)) + '\n')
# The words: each letter some collation takes for two, with its two, in words that tell where it
# sorts and how its accents and case compare; and the accents of letters in the same place.
two = {'æ': 'ae', 'œ': 'oe', 'ß': 'ss', 'þ': 'th', 'ĳ': 'ij', 'ȸ': 'db', 'ȹ': 'qp', 'ʣ': 'dz', 'ʤ': 'dʒ', 'ʦ': 'ts', 'ʧ': 'tʃ', 'ʩ': 'fŋ',
       'ʪ': 'ls', 'ʫ': 'lz', 'ƍ': 'zw', 'ƾ': 'ts', 'ǆ': 'dz', 'ǉ': 'lj', 'ǌ': 'nj', 'ỻ': 'll', 'װ': 'וו', 'ײ': 'יי', 'և': 'եւ', 'ꜳ': 'aa', 'ꜵ': 'ao'}
words = set()
for x, e in two.items():
    words.update([x, x.upper(), e, e.upper(), e[0].upper() + e[1:], x + 'b', e[0] + 'z', e[0] + 'a', x + 'a', e + 'a', 'a' + x, 'a' + e,
                  e[0] + '́' + e[1:], e + '́', x + '́'])
words.update('ae áe aé àe äe ǽ ǣ āē áé Æ AE Ae aE æe aee ææ aeae Æb aeb æz aez еж ёж её ёе ее ёё Её ЁЕ αβ άβ αά άα αα άά aσ ăσ ab ăb aă ăa '
             'ää aä äa u ü ú ǘ ǜ ǖ ṹ ṻ ứ ừ úü üú ǘa üá ua ǘu uǘ ůa ūa ŭa ι ϊ ί ΐ ἰ ἴ ἶ ῒ ιι ίι ιί ϊί e é è ê ë ě ẽ ē ĕ ė ę ệ ế ề éa eá èa '
             'eà ée eé ẹ́ é̩ o ø ó ǿ øa oá óa ł l ĺ ła lá đ d ď đa dá ss sś śs ſ s ſa sá и й ий йи і ї ії її Ї І'.split())
words = sorted(words)
open(f'{work}/words.txt', 'w').write('\n'.join(w.encode().hex() for w in words) + '\n')
wvalues = ','.join(f"({i}, X'{w.encode().hex()}')" for i, w in enumerate(words))
wms = ','.join(f"({i}, CAST(0x{w.encode('utf-16-le').hex()} AS nvarchar(20)))" for i, w in enumerate(words))
# The accents: `a` with each combining mark Local takes for an accent, and `a` alone (as 0).
marks = [c for lo, hi in [(0x300, 0x370), (0x1AB0, 0x1B00), (0x1DC0, 0x1E00), (0x20D0, 0x2100), (0xFE20, 0xFE30)] for c in range(lo, hi)]
open(f'{work}/marks.txt', 'w').write('\n'.join(map(str, [0] + marks)) + '\n')
kvalues = ','.join(f"({c}, X'{('a' + chr(c)).encode().hex()}')" for c in marks) + ",(0, X'61')"
kms = ','.join(f"({c}, CAST(0x{('a' + chr(c)).encode('utf-16-le').hex()} AS nvarchar(8)))" for c in marks) + ",(0, N'a')"
# l holds the letters, s the small ones, p every pair of small letters, w the words.
open(f'{work}/my.sql', 'w').write(f"""CREATE DATABASE m; USE m;
CREATE TABLE l (cp int PRIMARY KEY, c varchar(4) CHARACTER SET utf8mb4 COLLATE utf8mb4_bin);
INSERT INTO l (cp) VALUES {values};
UPDATE l SET c = CONVERT(CHAR(cp USING utf32) USING utf8mb4);
CREATE TABLE s (cp int PRIMARY KEY, c varchar(4) CHARACTER SET utf8mb4 COLLATE utf8mb4_bin);
INSERT INTO s SELECT cp, c FROM l WHERE cp IN ({small});
CREATE TABLE p (a int, b int, s varchar(8) CHARACTER SET utf8mb4 COLLATE utf8mb4_bin);
INSERT INTO p SELECT x.cp, y.cp, CONCAT(x.c, y.c) FROM s x, s y;
CREATE TABLE w (id int PRIMARY KEY, s varchar(20) CHARACTER SET utf8mb4 COLLATE utf8mb4_bin);
INSERT INTO w VALUES {wvalues};
CREATE TABLE k (cp int PRIMARY KEY, s varchar(8) CHARACTER SET utf8mb4 COLLATE utf8mb4_bin);
INSERT INTO k VALUES {kvalues};
""")
# SQL Server takes at most 1,000 rows in one VALUES.
inserts = '\n'.join(f"INSERT INTO dbo.l (cp) VALUES {','.join(f'({c})' for c in cps[i:i + 900])};" for i in range(0, len(cps), 900))
open(f'{work}/ms.sql', 'w').write(f"""SET NOCOUNT ON;
CREATE TABLE dbo.l (cp int PRIMARY KEY, c nvarchar(4) COLLATE Latin1_General_100_BIN2);
{inserts}
UPDATE dbo.l SET c = NCHAR(cp);
SELECT cp, c INTO dbo.s FROM dbo.l WHERE cp IN ({small});
CREATE TABLE dbo.p (a int, b int, s nvarchar(8) COLLATE Latin1_General_100_BIN2);
INSERT INTO dbo.p SELECT x.cp, y.cp, x.c + y.c FROM dbo.s x, dbo.s y;
CREATE TABLE dbo.w (id int PRIMARY KEY, s nvarchar(20) COLLATE Latin1_General_100_BIN2);
INSERT INTO dbo.w VALUES {wms};
CREATE TABLE dbo.k (cp int PRIMARY KEY, s nvarchar(8) COLLATE Latin1_General_100_BIN2);
INSERT INTO dbo.k VALUES {kms};
""")
EOF

mysql_in() { docker exec -i "$1" "$2" -uroot -p"$password" -N -B "${@:3}" 2>/dev/null; }
sqlcmd() { docker exec "$ms" /opt/mssql-tools18/bin/sqlcmd -C -S localhost -U sa -P "$password" -h -1 -W -s $'\t' -b "$@"; }
for i in $(seq 120); do
  mysql_in "$my" mysql -e 'SELECT 1' >/dev/null && mysql_in "$maria" mariadb -e 'SELECT 1' >/dev/null && sqlcmd -Q 'SELECT 1' >/dev/null 2>&1 && break
  sleep 2
done
mysql_in "$my" mysql < "$work/my.sql"
mysql_in "$maria" mariadb < "$work/my.sql"
docker cp "$work/ms.sql" "$ms:/tmp/ms.sql" >/dev/null
sqlcmd -i /tmp/ms.sql

columns=()
rank() { # name, command…: writes $work/<name> sorted by code point
  "${@:2}" | sort -n > "$work/$1"
  columns+=("$1")
}
for c in utf8mb4_0900_ai_ci utf8mb4_0900_as_ci utf8mb4_unicode_ci utf8mb4_unicode_520_ci utf8mb4_general_ci; do
  rank "$c" mysql_in "$my" mysql m -e "SELECT cp, DENSE_RANK() OVER (ORDER BY c COLLATE $c) FROM l"
done
for c in utf8mb4_uca1400_ai_ci utf8mb4_uca1400_as_ci; do
  rank "$c" mysql_in "$maria" mariadb m -e "SELECT cp, DENSE_RANK() OVER (ORDER BY c COLLATE $c) FROM l"
done
# MariaDB's collations of Unicode 4.0 and 5.2, from the same code as MySQL's: named apart.
for c in utf8mb4_unicode_ci utf8mb4_unicode_520_ci; do
  rank "mariadb_$c" mysql_in "$maria" mariadb m -e "SELECT cp, DENSE_RANK() OVER (ORDER BY c COLLATE $c) FROM l"
done
for c in Latin1_General_100_CI_AI Latin1_General_100_CI_AS SQL_Latin1_General_CP1_CI_AS Latin1_General_CI_AI Cyrillic_General_100_CI_AI Cyrillic_General_CI_AS; do
  rank "$c" sqlcmd -Q "SET NOCOUNT ON; SELECT cp, DENSE_RANK() OVER (ORDER BY c COLLATE $c) FROM dbo.l"
done

# Every collation must have ranked every letter; the ranks then go side by side.
for c in "${columns[@]}"; do
  cut -f1 "$work/$c" | diff -q - "$work/letters.txt" >/dev/null || { echo "$c: not every letter ranked" >&2; exit 1; }
  cut -f2 "$work/$c" > "$work/$c.rank"
done
{
  (IFS=$'\t'; echo "cp	${columns[*]}")
  paste "$work/letters.txt" $(for c in "${columns[@]}"; do echo "$work/$c.rank"; done)
} > "$here/letters.tsv"

# The expansions, also under the case-sensitive collations whose answers make.py reads: for each
# small letter, the least pair it equals (as a * 2097152 + b).
pairs() { # collation: the MySQL and MariaDB query
  echo "SELECT l.cp, MIN(p.a * 2097152 + p.b) FROM s l JOIN p ON l.c COLLATE $1 = p.s COLLATE $1
    WHERE p.a NOT IN (SELECT cp FROM l WHERE c COLLATE $1 = '') AND p.b NOT IN (SELECT cp FROM l WHERE c COLLATE $1 = '')
    GROUP BY l.cp"
}
ms_pairs() { # collation: the SQL Server query, which joins by hash only without the subqueries
  echo "SET NOCOUNT ON; SELECT cp INTO #ign FROM dbo.l WHERE c COLLATE $1 = N'';
    SELECT a, b, s INTO #p FROM dbo.p WHERE a NOT IN (SELECT cp FROM #ign) AND b NOT IN (SELECT cp FROM #ign);
    SELECT l.cp, MIN(CAST(p.a AS bigint) * 2097152 + p.b) FROM dbo.s l INNER HASH JOIN #p p ON l.c COLLATE $1 = p.s COLLATE $1 GROUP BY l.cp;"
}
expanded=()
expand() { # name, command…: writes $work/<name>.pairs
  # (SQL Server warns that the hint fixes the join's order; a collation may expand no letter.)
  "${@:2}" | { grep -v '^Warning' || true; } | sort -n > "$work/$1.pairs"
  expanded+=("$1")
}
for c in utf8mb4_0900_ai_ci utf8mb4_0900_as_ci utf8mb4_0900_as_cs utf8mb4_unicode_ci utf8mb4_unicode_520_ci utf8mb4_general_ci; do
  expand "$c" mysql_in "$my" mysql m -e "$(pairs "$c")"
done
for c in utf8mb4_uca1400_ai_ci utf8mb4_uca1400_as_ci; do
  expand "$c" mysql_in "$maria" mariadb m -e "$(pairs "$c")"
done
for c in utf8mb4_unicode_ci utf8mb4_unicode_520_ci; do
  expand "mariadb_$c" mysql_in "$maria" mariadb m -e "$(pairs "$c")"
done
for c in Latin1_General_100_CI_AI Latin1_General_100_CI_AS Latin1_General_100_CS_AS SQL_Latin1_General_CP1_CI_AS Latin1_General_CI_AI \
  Cyrillic_General_100_CI_AI Cyrillic_General_CI_AS; do
  expand "$c" sqlcmd -Q "$(ms_pairs "$c")"
done
# The accents' order: the rank of `a` with each mark under the accent-sensitive collations, `a`
# alone first (a mark of the same rank is one the collation ignores).
marked=()
rank_marks() { # name, command…: writes $work/<name>.marks, the ranks in the marks' order
  "${@:2}" | sort -n | cut -f2 > "$work/$1.marks"
  marked+=("$1")
}
rank_marks utf8mb4_0900_as_ci mysql_in "$my" mysql m -e "SELECT cp, DENSE_RANK() OVER (ORDER BY s COLLATE utf8mb4_0900_as_ci) FROM k"
rank_marks utf8mb4_uca1400_as_ci mysql_in "$maria" mariadb m -e "SELECT cp, DENSE_RANK() OVER (ORDER BY s COLLATE utf8mb4_uca1400_as_ci) FROM k"
for c in Latin1_General_100_CI_AS SQL_Latin1_General_CP1_CI_AS; do
  rank_marks "$c" sqlcmd -Q "SET NOCOUNT ON; SELECT cp, DENSE_RANK() OVER (ORDER BY s COLLATE $c) FROM dbo.k"
done
{
  (IFS=$'\t'; echo "cp	${marked[*]}")
  paste "$work/marks.txt" $(for c in "${marked[@]}"; do echo "$work/$c.marks"; done)
} > "$here/marks.tsv"

python3 - "$work" "$here/expansions.tsv" "${expanded[@]}" <<'EOF'
import sys
work, out, names = sys.argv[1], sys.argv[2], sys.argv[3:]
pairs = {}
for name in names:
    for line in open(f'{work}/{name}.pairs'):
        cp, code = map(int, line.split())
        pairs.setdefault(cp, {})[name] = f'{code >> 21}+{code & 0x1FFFFF}'
with open(out, 'w') as f:
    f.write('\t'.join(['cp'] + names) + '\n')
    for cp in sorted(pairs):
        f.write('\t'.join([str(cp)] + [pairs[cp].get(name, '-') for name in names]) + '\n')
EOF
python3 "$here/make.py"

# The words, under the collations of letters.tsv and two more: SQL Server's case-sensitive one
# without accents, and Greek's.
ranked=()
rank_words() { # name, command…: writes $work/<name>.words, the ranks in the words' order
  "${@:2}" | sort -n | cut -f2 > "$work/$1.words"
  ranked+=("$1")
}
for c in utf8mb4_0900_ai_ci utf8mb4_0900_as_ci utf8mb4_unicode_ci utf8mb4_unicode_520_ci utf8mb4_general_ci; do
  rank_words "$c" mysql_in "$my" mysql m -e "SELECT id, DENSE_RANK() OVER (ORDER BY s COLLATE $c) FROM w"
done
for c in utf8mb4_uca1400_ai_ci utf8mb4_uca1400_as_ci; do
  rank_words "$c" mysql_in "$maria" mariadb m -e "SELECT id, DENSE_RANK() OVER (ORDER BY s COLLATE $c) FROM w"
done
for c in utf8mb4_unicode_ci utf8mb4_unicode_520_ci; do
  rank_words "mariadb_$c" mysql_in "$maria" mariadb m -e "SELECT id, DENSE_RANK() OVER (ORDER BY s COLLATE $c) FROM w"
done
for c in Latin1_General_100_CI_AI Latin1_General_100_CI_AS SQL_Latin1_General_CP1_CI_AS Latin1_General_CI_AI Cyrillic_General_100_CI_AI \
  Cyrillic_General_CI_AS Latin1_General_100_CS_AI Greek_CI_AS; do
  rank_words "$c" sqlcmd -Q "SET NOCOUNT ON; SELECT id, DENSE_RANK() OVER (ORDER BY s COLLATE $c) FROM dbo.w"
done
for c in "${ranked[@]}"; do
  [ "$(wc -l < "$work/$c.words")" = "$(wc -l < "$work/words.txt")" ] || { echo "$c: not every word ranked" >&2; exit 1; }
done
{
  (IFS=$'\t'; echo "word	${ranked[*]}")
  paste "$work/words.txt" $(for c in "${ranked[@]}"; do echo "$work/$c.words"; done)
} > "$here/words.tsv"

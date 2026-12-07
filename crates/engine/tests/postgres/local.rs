//! Local against PostgreSQL: the round trip of every type (`common::round_trip`), and the
//! orders of enums, addresses and arrays the schema session reads.

use super::*;

/// The round trip through Local (see `common::round_trip`): integers, numerics too wide and too
/// small for doubles with NaN and the infinities, numerics that fit, floats with NaN, booleans,
/// uuids, text, bytes, dates and timestamps. The server's answers are the expected ones.
#[test]
#[ignore = "needs Docker; see the file header"]
fn values_answer_the_same_in_local() {
    use common::{Trip, round_trip, same_bool, same_number, same_text};
    let rig = Rig::start(&[PgTls::Off]);
    let tiny = format!("0.{}1", "0".repeat(399));
    rig.psql(
        0,
        &format!(
            "CREATE TABLE ints (id int PRIMARY KEY, v bigint);
             INSERT INTO ints VALUES (1, NULL), (2, 0), (3, -1), (4, -9223372036854775808), (5, 9223372036854775807), (6, 2), (7, 10), (8, 2);
             CREATE TABLE wide (id int PRIMARY KEY, v numeric);
             INSERT INTO wide VALUES (1, NULL), (2, 0), (3, 10.50), (4, 10.5), (5, -0.0), (6, 123456789012345), (7, 1234567890123456),
               (8, 12345678901234567890.123), (9, -12345678901234567890.123), (10, {tiny}), (11, -{tiny}), (12, 'NaN'),
               (13, 'Infinity'), (14, '-Infinity'), (15, 9), (16, 100), (17, 0.1), (18, 1234567890123456789012345678901234567890);
             CREATE TABLE fits (id int PRIMARY KEY, v numeric(12,2));
             INSERT INTO fits VALUES (1, 10.50), (2, -3), (3, 9), (4, 100), (5, NULL), (6, 0.1), (7, 1234567890.12), (8, 10.5);
             CREATE TABLE floats (id int PRIMARY KEY, v double precision);
             INSERT INTO floats VALUES (1, 'NaN'), (2, 'Infinity'), (3, '-Infinity'), (4, -0.0), (5, 0), (6, 1e308), (7, 5e-324),
               (8, 0.1), (9, NULL), (10, 9), (11, 100);
             CREATE TABLE bools (id int PRIMARY KEY, v boolean);
             INSERT INTO bools VALUES (1, true), (2, false), (3, NULL), (4, true);
             CREATE TABLE uuids (id int PRIMARY KEY, v uuid);
             INSERT INTO uuids VALUES (1, 'a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11'), (2, 'B0EEBC99-9C0B-4EF8-BB6D-6BB9BD380A12'),
               (3, '00000000-0000-0000-0000-000000000000'), (4, NULL), (5, 'ffffffff-ffff-ffff-ffff-ffffffffffff');
             CREATE TABLE texts (id int PRIMARY KEY, v text);
             INSERT INTO texts VALUES (1, 'a'), (2, 'B'), (3, 'b '), (4, ''), (5, 'ä'), (6, NULL), (7, '10'), (8, '9'), (9, 'a');
             CREATE TABLE padded (id int PRIMARY KEY, v char(4));
             INSERT INTO padded VALUES (1, 'ab'), (2, 'ab  '), (3, 'abcd'), (4, NULL);
             CREATE TABLE bytes (id int PRIMARY KEY, v bytea);
             INSERT INTO bytes VALUES (1, '\\x00'), (2, ''), (3, '\\xff10'), (4, '\\x01'), (5, NULL);
             CREATE TABLE days (id int PRIMARY KEY, v date);
             INSERT INTO days VALUES (1, '2024-02-29'), (2, '0001-01-01'), (3, '9999-12-31'), (4, NULL), (5, '2024-01-01');
             CREATE TABLE stamps (id int PRIMARY KEY, v timestamp(3));
             INSERT INTO stamps VALUES (1, '2024-02-29 13:45:01.123'), (2, '2024-02-29 13:45:01'), (3, '2024-02-29 09:00:00'), (4, NULL),
               (5, '2024-02-29 00:00:00'), (6, 'infinity'), (7, '-infinity');
             CREATE TABLE smalls (id int PRIMARY KEY, v smallint);
             INSERT INTO smalls VALUES (1, -32768), (2, 32767), (3, 9), (4, 10), (5, NULL);
             CREATE TABLE singles (id int PRIMARY KEY, v real);
             INSERT INTO singles VALUES (1, 1.5), (2, 0.1), (3, 'NaN'), (4, 'Infinity'), (5, 9), (6, 100), (7, NULL);
             CREATE TABLE cash (id int PRIMARY KEY, v money);
             INSERT INTO cash VALUES (1, 10.50), (2, -3), (3, 9), (4, 100), (5, 1234567.89), (6, NULL), (7, 10.5);
             CREATE EXTENSION IF NOT EXISTS citext;
             CREATE TABLE nocase (id int PRIMARY KEY, v citext);
             INSERT INTO nocase VALUES (1, 'a'), (2, 'A'), (3, 'b'), (4, 'B'), (5, 'ä'), (6, NULL), (7, 'Straße');
             CREATE TABLE docs (id int PRIMARY KEY, v jsonb);
             INSERT INTO docs VALUES (1, '{{\"a\": 1, \"b\": [1, 2]}}'), (2, '{{\"b\": [1, 2], \"a\": 1}}'), (3, '[]'), (4, NULL), (5, '\"x\"'),
               (6, '5'), (7, '[5]'), (8, '[1, 2]'), (9, 'null'), (10, 'true'), (11, 'false'), (12, '{{}}'), (13, '{{\"b\": 1}}'), (14, '{{\"aa\": 1}}'),
               (15, '[[]]'), (16, '[null]'), (17, '1.0'), (18, '1'), (19, '-0.5'), (20, '\"ab\"'), (21, '{{\"a\": \"x\"}}'), (22, '{{\"a\": [1]}}'),
               (23, '[{{}}]'), (24, '{{\"a\": 1, \"a\": 2}}'), (25, '\"\\u00e4\"'), (26, '[true, {{\"a\": null}}]'), (27, '12345678901234567890.5');
             CREATE TABLE doc_lists (id int PRIMARY KEY, v jsonb[]);
             INSERT INTO doc_lists VALUES (1, ARRAY['{{\"a\": 1}}'::jsonb, '[]']), (2, ARRAY['5'::jsonb]), (3, ARRAY['\"x\"'::jsonb, NULL]), (4, NULL),
               (5, ARRAY['{{\"b\": 1, \"a\": 2}}'::jsonb]), (6, ARRAY['[1, 2]'::jsonb]), (7, ARRAY['5.0'::jsonb]);
             CREATE TABLE boxes (id int PRIMARY KEY, v box);
             INSERT INTO boxes VALUES (1, '(1,1),(0,0)'), (2, '(2,0.5),(0,0)'), (3, '(3,3),(2,2)'), (4, '(2,2),(0,0)'), (5, NULL), (6, '(0,0),(0,0)'),
               (7, '(-1,-1),(1.5,1)');
             CREATE TABLE box_lists (id int PRIMARY KEY, v box[]);
             INSERT INTO box_lists VALUES (1, ARRAY['(1,1),(0,0)'::box, '(2,2),(0,0)']), (2, ARRAY['(3,3),(2,2)'::box]), (3, NULL);
             CREATE TABLE spans_of_ints (id int PRIMARY KEY, v int4range);
             INSERT INTO spans_of_ints VALUES (1, '[1,5)'), (2, 'empty'), (3, '(,5)'), (4, '[1,)'), (5, '[1,3)'), (6, '[0,9)'), (7, '(,)'), (8, NULL),
               (9, '[1,4]'), (10, '[2,2]');
             CREATE TABLE spans_of_numbers (id int PRIMARY KEY, v numrange);
             INSERT INTO spans_of_numbers VALUES (1, '[1,5]'), (2, '(1,5)'), (3, '[1,5)'), (4, '(1,5]'), (5, '[1,)'), (6, '(,5]'), (7, NULL), (8, '[1.0,5.00]'),
               (9, '[10,20)'), (10, '[9,20)');
             CREATE TABLE spans_of_days (id int PRIMARY KEY, v daterange);
             INSERT INTO spans_of_days VALUES (1, '[2024-01-01,2024-02-01)'), (2, '[2024-01-01,)'), (3, '[-infinity,2024-01-01)'), (4, NULL),
               (5, '[2023-12-31,2024-01-01]');
             CREATE TABLE spans_of_stamps (id int PRIMARY KEY, v tsrange);
             INSERT INTO spans_of_stamps VALUES (1, '[2024-01-01 00:00,2024-02-01 00:00)'), (2, '(2024-01-01 00:00,2024-02-01 12:30]'), (3, NULL),
               (4, '[2024-01-01 09:00,)'), (5, 'empty');
             CREATE TABLE multi_spans (id int PRIMARY KEY, v int4multirange);
             INSERT INTO multi_spans VALUES (1, '{{}}'), (2, '{{[1,3)}}'), (3, '{{[1,3),[5,7)}}'), (4, '{{[0,1)}}'), (5, '{{[1,4)}}'), (6, NULL), (7, '{{[1,3),[5,7)}}');
             CREATE TABLE span_lists (id int PRIMARY KEY, v int4range[]);
             INSERT INTO span_lists VALUES (1, ARRAY['[1,5)'::int4range, 'empty']), (2, ARRAY['empty'::int4range]), (3, ARRAY['(,5)'::int4range]), (4, NULL),
               (5, ARRAY['[1,5)'::int4range]);
             CREATE TYPE floatrange AS RANGE (subtype = float8);
             CREATE TABLE float_spans (id int PRIMARY KEY, v floatrange);
             INSERT INTO float_spans VALUES (1, '[1.5,2.5]'), (2, '(1.5,2.5)'), (3, '[-Infinity,0)'), (4, NULL), (5, '[1.50,2.5]'), (6, '[10,20)'), (7, '[9,20)');
             CREATE TYPE pair AS (n int, t text, d date);
             CREATE TABLE pairs (id int PRIMARY KEY, v pair);
             INSERT INTO pairs VALUES (1, ROW(1, 'a b', NULL)), (2, ROW(1, 'a b', '2024-01-01')), (3, ROW(NULL, 'x', NULL)), (4, ROW(NULL, NULL, NULL)), (5, ROW(10, 'a', NULL)),
               (6, ROW(9, 'b', NULL)), (7, ROW(1, '', NULL)), (8, ROW(1, 'quote\"d,', '2024-02-29')), (9, ROW(1, 'a b', NULL)), (10, ROW(1, NULL, NULL));
             CREATE TABLE pair_lists (id int PRIMARY KEY, v pair[]);
             INSERT INTO pair_lists VALUES (1, ARRAY[ROW(1, 'a,b', NULL)::pair]), (2, ARRAY[ROW(2, 'a', NULL)::pair, NULL]), (3, NULL),
               (4, ARRAY[ROW(1, 'a,b', NULL)::pair, ROW(1, 'a', NULL)::pair]);
             CREATE TYPE nest AS (p pair, tags int[], r int4range);
             CREATE TABLE nests (id int PRIMARY KEY, v nest);
             INSERT INTO nests VALUES (1, ROW(ROW(1, 'a', NULL)::pair, ARRAY[10], '[1,5)')), (2, ROW(ROW(1, 'a', NULL)::pair, ARRAY[9, 1], 'empty')), (3, ROW(NULL, NULL, NULL)),
               (4, ROW(ROW(2, 'a', NULL)::pair, NULL, NULL)), (5, ROW(ROW(1, 'a', NULL)::pair, ARRAY[10], '(,)'));
             CREATE TABLE cash_lists (id int PRIMARY KEY, v money[]);
             INSERT INTO cash_lists VALUES (1, ARRAY[10.50, -3]::money[]), (2, ARRAY[1234567.89]::money[]), (3, ARRAY[9, NULL]::money[]), (4, NULL),
               (5, ARRAY[10.5]::money[]), (6, ARRAY[100]::money[]), (7, ARRAY[-92233720368547758.08]::money[]);
             CREATE TABLE plain_json (id int PRIMARY KEY, v json);
             INSERT INTO plain_json VALUES (1, '{{\"a\": 1,  \"b\": 2}}'), (2, '[1, 2]'), (3, NULL);
             CREATE TABLE clock (id int PRIMARY KEY, v time(3));
             INSERT INTO clock VALUES (1, '13:45:01.123'), (2, '13:45:01'), (3, '09:00:00'), (4, NULL), (5, '00:00:00'), (6, '23:59:59.999');
             CREATE TABLE clock_tz (id int PRIMARY KEY, v timetz(0));
             INSERT INTO clock_tz VALUES (1, '12:00:00+02'), (2, '11:00:00+00'), (3, '10:00:00+00'), (4, NULL), (5, '09:30:00-01');
             CREATE TABLE instants (id int PRIMARY KEY, v timestamptz(0));
             INSERT INTO instants VALUES (1, '2024-02-29 12:00:00+02'), (2, '2024-02-29 11:00:00+00'), (3, '2024-02-29 10:00:00+00'),
               (4, NULL), (5, '2024-02-29 00:00:00+00'), (6, 'infinity');
             CREATE TABLE spans (id int PRIMARY KEY, v interval);
             INSERT INTO spans VALUES (1, '1 day'), (2, '2 days'), (3, '10 days'), (4, '1 mon'), (5, '30 days'), (6, '-1 days +02:00:00'),
               (7, '01:00:00'), (8, '1 year'), (9, NULL), (10, '00:00:00'), (11, '-00:30:00'), (12, '1 day 00:00:01.5');
             CREATE TYPE mood AS ENUM ('sad', 'ok', 'happy');
             CREATE TABLE hosts (id int PRIMARY KEY, v inet);
             INSERT INTO hosts VALUES (1, '10.0.0.1'), (2, '9.0.0.1'), (3, '192.168.1.0/24'), (4, '::1'), (5, NULL), (6, '10.0.0.1'),
               (7, '10.0.0.1/8'), (8, '10.0.0.0/8'), (9, '10.0.0.0/16'), (10, '::ffff:1.2.3.4'), (11, '2001:db8::/32'), (12, '0.0.0.0/0'),
               (13, '::/0'), (14, '10.0.0.1/32'), (15, '255.255.255.255'), (16, '2001:db8::1/32'), (17, '9.255.255.255/7');
             CREATE TABLE nets (id int PRIMARY KEY, v cidr);
             INSERT INTO nets VALUES (1, '10.0.0.0/8'), (2, '10.0.0.0/16'), (3, '10.1.0.0/16'), (4, '2001:db8::/32'), (5, NULL),
               (6, '192.168.0.0/24'), (7, '10.0.0.0/8'), (8, '0.0.0.0/0'), (9, '10.0.0.0/32');
             CREATE TABLE flags (id int PRIMARY KEY, v bit(4));
             INSERT INTO flags VALUES (1, B'1010'), (2, B'0001'), (3, B'1111'), (4, NULL), (5, B'1010');
             CREATE TABLE lists (id int PRIMARY KEY, v int[]);
             INSERT INTO lists VALUES (1, '{{1,2}}'), (2, '{{10}}'), (3, '{{9}}'), (4, '{{}}'), (5, NULL), (6, ARRAY[1, NULL]),
               (7, ARRAY[[1, 2], [3, 4]]), (8, ARRAY[1, 2, 3, 4]), (9, '[0:1]={{1,2}}'), (10, ARRAY[1, 2]), (11, ARRAY[NULL]::int[]),
               (12, ARRAY[-5]), (13, ARRAY[[1, 2]]), (14, ARRAY[[1], [2]]), (15, ARRAY[2147483647, -2147483648]);
             CREATE TABLE word_lists (id int PRIMARY KEY, v text[] COLLATE \"C\");
             INSERT INTO word_lists VALUES (1, ARRAY['a', 'b']), (2, ARRAY['B']), (3, ARRAY['a b', NULL]), (4, ARRAY['NULL']), (5, NULL),
               (6, ARRAY['', 'x']), (7, ARRAY['a,b']), (8, ARRAY['a']), (9, ARRAY['quote\"d', 'back\\slash']), (10, ARRAY['ä']),
               (11, ARRAY['{{}}']), (12, ARRAY['a', 'b']), (13, ARRAY[' a']);
             CREATE TABLE number_lists (id int PRIMARY KEY, v numeric[]);
             INSERT INTO number_lists VALUES (1, ARRAY[1.5, 2]), (2, ARRAY[10.50]), (3, ARRAY['NaN'::numeric]), (4, ARRAY[-1]), (5, NULL),
               (6, ARRAY[10.5]), (7, ARRAY[12345678901234567890.123]), (8, ARRAY[1.50, 2.0]), (9, ARRAY['Infinity'::numeric, 1]),
               (10, ARRAY[9]), (11, ARRAY[100]);
             CREATE TABLE float_lists (id int PRIMARY KEY, v float8[]);
             INSERT INTO float_lists VALUES (1, ARRAY['NaN'::float8]), (2, ARRAY['Infinity'::float8, 1]), (3, ARRAY[-0.0::float8]),
               (4, ARRAY[0::float8]), (5, ARRAY[1e308::float8]), (6, NULL), (7, ARRAY['-Infinity'::float8]), (8, ARRAY[0.1::float8]);
             CREATE TABLE day_lists (id int PRIMARY KEY, v date[]);
             INSERT INTO day_lists VALUES (1, ARRAY['2024-02-29'::date]), (2, ARRAY['infinity'::date]), (3, ARRAY['0001-01-01'::date, NULL]),
               (4, NULL), (5, ARRAY['2024-01-01'::date, '2024-02-29'::date]);
             CREATE TABLE nocase_lists (id int PRIMARY KEY, v citext[]);
             INSERT INTO nocase_lists VALUES (1, ARRAY['a', 'B']::citext[]), (2, ARRAY['A', 'b']::citext[]), (3, ARRAY['c']::citext[]), (4, NULL);
             CREATE TABLE host_lists (id int PRIMARY KEY, v inet[]);
             INSERT INTO host_lists VALUES (1, ARRAY['10.0.0.1'::inet]), (2, ARRAY['9.0.0.1'::inet, '::1']), (3, ARRAY['::1'::inet]), (4, NULL),
               (5, ARRAY['10.0.0.1/8'::inet]);
             CREATE TABLE markup (id int PRIMARY KEY, v xml);
             INSERT INTO markup VALUES (1, '<a>1</a>'), (2, '<b/>'), (3, NULL);"
        ),
    );
    // A value added later, before another, sorts by its place, not by when it was added. Not in
    // the statement above: one transaction may not use a value it added.
    rig.psql(0, "ALTER TYPE mood ADD VALUE 'meh' BEFORE 'ok'");
    rig.psql(
        0,
        "CREATE TABLE moods (id int PRIMARY KEY, v mood);
         INSERT INTO moods VALUES (1, 'happy'), (2, 'sad'), (3, 'ok'), (4, NULL), (5, 'sad'), (6, 'meh');
         CREATE TABLE mood_lists (id int PRIMARY KEY, v mood[]);
         INSERT INTO mood_lists VALUES (1, ARRAY['happy', 'sad']::mood[]), (2, ARRAY['sad']::mood[]), (3, ARRAY['meh', 'ok']::mood[]),
           (4, NULL), (5, ARRAY['ok']::mood[]), (6, ARRAY['sad', NULL]::mood[]);",
    );
    let mut h = engine(&rig, vec![rig.direct("pg", 0)], |_| {});
    h.open(1, "pg");
    h.open(2, LOCAL_CONNECTION_ID);
    let trips = [
        Trip::new("ints", same_number).probes(&["2", "-9223372036854775808", "1.5"]),
        // Local writes a number with more digits than a double holds as a string for SQLite.
        Trip::new("wide", same_number).probes(&["0", "10.5", "9", "12345678901234567890.123", "-12345678901234567890.123", "'NaN'", "'-Infinity'"]).exact(),
        Trip::new("fits", same_number).probes(&["0", "10.5", "9", "1234567890.12"]),
        Trip::new("floats", same_number).probes(&["0", "0.1", "1e308", "'NaN'"]),
        Trip::new("bools", same_bool).probes(&["true"]),
        Trip::new("uuids", same_text).probes(&["'b0eebc99-9c0b-4ef8-bb6d-6bb9bd380a12'"]),
        // The server sorts text by its collation.
        Trip::new("texts", same_text).unordered(),
        Trip::new("padded", same_text).unordered(),
        Trip::new("bytes", same_text),
        Trip::new("days", same_text).probes(&["'2024-02-29'"]),
        Trip::new("stamps", same_text).probes(&["'2024-02-29 13:45:01'", "'2024-02-29'", "'infinity'"]),
        Trip::new("smalls", same_number).probes(&["9", "-32768"]),
        // Not `= 0.1`: PostgreSQL compares the float4 0.1 with the double 0.1, which differ;
        // Local keeps the shortest decimal the server writes, so 0.1 is 0.1 there.
        Trip::new("singles", same_number).probes(&["1.5", "'NaN'"]),
        // PostgreSQL compares money only with money (`'$10.50'`), Local with numbers.
        Trip::new("cash", same_number),
        // citext sorts by the database's locale; equal is without case.
        Trip::new("nocase", same_text).probes(&["'a'", "'STRASSE'", "'B'"]).unordered().skip(&[
            "SELECT id FROM {t} WHERE v < 'a' ORDER BY id",
            "SELECT id FROM {t} WHERE v > 'a' ORDER BY id",
            "SELECT id FROM {t} WHERE v < 'STRASSE' ORDER BY id",
            "SELECT id FROM {t} WHERE v > 'STRASSE' ORDER BY id",
            "SELECT id FROM {t} WHERE v < 'B' ORDER BY id",
            "SELECT id FROM {t} WHERE v > 'B' ORDER BY id",
        ]),
        // jsonb by its own order: by type, arrays and objects by their size first, then element
        // by element and key by key in storage order (keys by length first); a scalar alone sorts
        // after an empty array. Strings by bytes: the rig's database collation sorts as `C`.
        Trip::new("docs", same_text).probes(&["'{\"a\": 1, \"b\": [1, 2]}'", "'{\"b\": [1,2], \"a\": 1.0}'", "'5'", "'[]'", "'\"x\"'", "'null'", "'{}'"]),
        Trip::new("doc_lists", same_text).probes(&["'{5}'", "'{\"{\\\"a\\\": 2, \\\"b\\\": 1}\"}'"]),
        // Boxes by area, as `box_lt` and `box_eq`. The server has no order and no `DISTINCT` for
        // them (no btree operator class), nor any comparison of box arrays.
        Trip::new("boxes", same_text).probes(&["'(1,1),(0,0)'", "'(2,1),(0,0)'", "'(0,0),(0,0)'"]).unordered().skip(&["SELECT count(DISTINCT v) FROM {t}"]),
        Trip::new("box_lists", same_text).values_only(),
        // Ranges by their bounds, as `range_cmp`: empty first, then the lower bound, then the upper.
        Trip::new("spans_of_ints", same_text).probes(&["'[1,5)'", "'empty'", "'[1,3)'", "'(,)'", "'[2,3)'"]),
        Trip::new("spans_of_numbers", same_text).probes(&["'[1,5]'", "'(1,5)'", "'[1,5)'", "'[9,20)'"]),
        Trip::new("spans_of_days", same_text).probes(&["'[2024-01-01,2024-02-01)'", "'[2024-01-01,)'"]),
        Trip::new("spans_of_stamps", same_text).probes(&["'[\"2024-01-01 00:00:00\",\"2024-02-01 00:00:00\")'", "'empty'"]),
        Trip::new("multi_spans", same_text).probes(&["'{[1,3)}'", "'{}'", "'{[1,3),[5,7)}'"]),
        Trip::new("span_lists", same_text).probes(&["'{\"[1,5)\",empty}'", "'{empty}'"]),
        // A range type of the database's own: its element type comes from the schema session.
        Trip::new("float_spans", same_text).probes(&["'[1.5,2.5]'", "'[9,20)'"]),
        // Composite values field by field, NULL after every value; an array of them, and one with
        // a composite, an array and a range inside. PostgreSQL reads no literal of a composite
        // type without a cast, which SQLite does not know: the probes are the table's own values.
        Trip::new("pairs", same_text)
            .probes(&[
                "(SELECT v FROM {t} WHERE id = 1)",
                "(SELECT v FROM {t} WHERE id = 6)",
                "(SELECT v FROM {t} WHERE id = 3)",
                "(SELECT v FROM {t} WHERE id = 10)",
            ])
            .composite(),
        Trip::new("pair_lists", same_text).probes(&["'{\"(1,\\\"a,b\\\",)\"}'"]),
        Trip::new("nests", same_text).probes(&["(SELECT v FROM {t} WHERE id = 1)", "(SELECT v FROM {t} WHERE id = 4)"]).composite(),
        // `money[]` reads as numbers, as `money` does, and sorts so.
        Trip::new("cash_lists", same_text).probes(&["'{10.5,-3}'", "'{9}'"]),
        Trip::new("plain_json", same_text).values_only(),
        Trip::new("clock", same_text).probes(&["'13:45:01'", "'09:00'"]),
        Trip::new("clock_tz", same_text).probes(&["'11:00:00+00'", "'10:00:00+00'"]),
        Trip::new("instants", same_text).probes(&["'2024-02-29 10:00:00+00'", "'2024-02-29'", "'2024-02-29 12:00:00+02'"]),
        Trip::new("spans", same_text).probes(&["'1 day'", "'30 days'", "'00:00:00'"]),
        // An enum in the order its values were declared, `meh` added later before `ok`.
        Trip::new("moods", same_text).probes(&["'ok'", "'meh'", "'sad'"]),
        // Addresses by family, network and mask, as `network_cmp`.
        Trip::new("hosts", same_text).probes(&["'10.0.0.1'", "'10.0.0.0/8'", "'10.0.0.1/8'", "'::1'", "'0.0.0.0/0'"]),
        Trip::new("nets", same_text).probes(&["'10.0.0.0/8'", "'2001:db8::/32'"]),
        // `B'1010'` is PostgreSQL's syntax for a bit string.
        Trip::new("flags", same_text),
        // Arrays element by element, then by length, dimensions and bounds, as `array_cmp`.
        Trip::new("lists", same_text).probes(&["'{1,2}'", "'{9}'", "'{}'", "'{1,NULL}'", "'[0:1]={1,2}'"]),
        Trip::new("word_lists", same_text).probes(&["'{a,b}'", "'{B}'", "'{NULL}'", "'{\"a b\",NULL}'"]),
        Trip::new("number_lists", same_text).probes(&["'{10.5}'", "'{1.5,2}'", "'{NaN}'"]),
        Trip::new("float_lists", same_text).probes(&["'{0}'", "'{NaN}'", "'{Infinity,1}'"]),
        Trip::new("day_lists", same_text).probes(&["'{2024-02-29}'", "'{infinity}'"]),
        // citext sorts by the database's locale (see `nocase`); equal is without case.
        Trip::new("nocase_lists", same_text)
            .probes(&["'{a,b}'"])
            .unordered()
            .skip(&["SELECT id FROM {t} WHERE v < '{a,b}' ORDER BY id", "SELECT id FROM {t} WHERE v > '{a,b}' ORDER BY id"]),
        Trip::new("host_lists", same_text).probes(&["'{10.0.0.1}'"]),
        Trip::new("mood_lists", same_text).probes(&["'{sad}'", "'{meh,ok}'"]),
        Trip::new("markup", same_text).values_only(),
    ];
    let problems = round_trip(&mut h, "pg", 1, 2, &trips);
    assert!(problems.is_empty(), "{} differences:\n{}", problems.len(), problems.join("\n"));

    // A value added while the engine's sessions are open: the next pin reads the enum again.
    rig.psql(0, "ALTER TYPE mood ADD VALUE 'awful' BEFORE 'sad'");
    rig.psql(0, "INSERT INTO moods VALUES (7, 'awful'), (8, 'happy'); INSERT INTO mood_lists VALUES (7, ARRAY['awful']::mood[])");
    let trips = [Trip::new("moods", same_text).probes(&["'awful'", "'sad'"]), Trip::new("mood_lists", same_text).probes(&["'{awful}'"])];
    let problems = round_trip(&mut h, "pg", 1, 2, &trips);
    assert!(problems.is_empty(), "{} differences after ADD VALUE:\n{}", problems.len(), problems.join("\n"));
}

/// A run's enums get their order from the connection's schema session, after the columns and
/// without the run waiting: an enum, a domain over one and arrays of both, read by the type's
/// id, with a value `ALTER TYPE … ADD VALUE … BEFORE` added while the sessions are open in its
/// place. A result without such columns asks nothing. Inside an open transaction the run's grid
/// and a pin on the tab get the order alike, and the transaction goes on untouched.
#[test]
#[ignore = "needs Docker; see the file header"]
fn enums_get_their_order_from_the_schema_session() {
    use common::{orders_of, pin_on_tab, told_orders};
    use kvero_core::collate::Order;
    use kvero_core::driver::{SchemaSource, TextRules};
    let rig = Rig::start(&[PgTls::Off]);
    rig.psql(
        0,
        "CREATE TYPE mood AS ENUM ('sad', 'ok', 'happy'); CREATE DOMAIN good_mood AS mood;
         CREATE TABLE moods (id int PRIMARY KEY, v mood, d good_mood, l mood[], dl good_mood[], a inet, n int);
         INSERT INTO moods VALUES (1, 'happy', 'ok', '{happy,sad}', '{ok}', '10.0.0.1', 1), (2, 'sad', 'sad', '{ok}', NULL, '::1', 2),
           (3, 'ok', 'happy', NULL, '{sad,happy}', NULL, 3);",
    );
    let mood = |labels: &[&str]| Order::enumeration(labels.iter().map(|s| s.to_string()).collect(), TextRules::EXACT);
    let mut h = engine(&rig, vec![rig.direct("pg", 0)], |_| {});
    h.open(1, "pg");
    h.open(2, LOCAL_CONNECTION_ID);
    let o = h.run(1, "SELECT v, d, l, dl, a, n FROM moods ORDER BY id", true);
    assert!(o.summary.error.is_none(), "{:?}", o.summary.error);
    let columns = o.sets[0].columns();
    assert!(columns[..4].iter().all(|c| c.order.is_none() && matches!(c.schema_source, Some(SchemaSource::PostgresType(_)))), "{columns:?}");
    assert_eq!((columns[4].order.clone(), columns[4].schema_source.clone()), (Some(Order::Network), None), "a built-in type has its order at once");
    assert_eq!(columns[5].schema_source, None);
    let run = h.last_run[&1];
    let sad_ok_happy = mood(&["sad", "ok", "happy"]);
    let want =
        vec![Some(sad_ok_happy.clone()), Some(sad_ok_happy.clone()), Some(Order::array(sad_ok_happy.clone())), Some(Order::array(sad_ok_happy)), None, None];
    assert_eq!(orders_of(&mut h, 1, run, 0), want);

    // Nothing to ask for a result without enums: no orders come for it before the next run's.
    let plain = h.run(1, "SELECT a, n, ARRAY[n] FROM moods", true);
    assert!(plain.sets[0].columns().iter().all(|c| c.schema_source.is_none()));
    let plain_run = h.last_run[&1];

    // A value added before another while the sessions are open takes its place.
    rig.psql(0, "ALTER TYPE mood ADD VALUE 'meh' BEFORE 'ok'");
    h.run(1, "SELECT v FROM moods", true);
    let run = h.last_run[&1];
    assert_eq!(orders_of(&mut h, 1, run, 0), vec![Some(mood(&["sad", "meh", "ok", "happy"]))]);
    assert!(!told_orders(&h, 1, plain_run), "a result without enums asked nothing");

    // Inside an open transaction, with a row only it sees.
    let ok = |h: &mut Harness, sql: &str| {
        let o = h.run(1, sql, true);
        assert!(o.summary.error.is_none(), "{sql}: {:?}", o.summary.error);
    };
    ok(&mut h, "BEGIN");
    ok(&mut h, "INSERT INTO moods (id, v) VALUES (4, 'meh')");
    ok(&mut h, "SELECT id, v FROM moods");
    let run = h.last_run[&1];
    assert_eq!(orders_of(&mut h, 1, run, 0), vec![None, Some(mood(&["sad", "meh", "ok", "happy"]))]);
    assert_eq!(pin_on_tab(&mut h, "in_tx", "pg", "SELECT id, v FROM moods", 1), JobEnd::Done(4));
    let declared = h.run(2, "SELECT sql FROM sqlite_master WHERE name = 'in_tx'", false).text(0, 0, 0);
    assert!(declared.contains("ENUM TEXT COLLATE enum_"), "{declared}");
    let sorted = h.run(2, "SELECT group_concat(v, ' ') FROM (SELECT v FROM in_tx ORDER BY v, id)", false);
    assert_eq!(sorted.text(0, 0, 0), "sad meh ok happy");
    // The transaction is as it was: its row is there, and it is not aborted.
    let o = h.run(1, "SELECT count(*) FROM moods", false);
    assert_eq!(o.text(0, 0, 0), "4");
    assert_eq!(h.run(1, "ROLLBACK", false).summary.error, None);
    assert_eq!(h.run(1, "SELECT count(*) FROM moods", false).text(0, 0, 0), "3");
}

/// An enum type made in the tab's own open transaction, not committed yet: the schema session
/// cannot see it, so the tab's session reads its order after the run, in a savepoint, between
/// the user's statements. The grid and a pin on the tab get it, and the transaction goes on as
/// it was: the user's next statements run in it, no savepoint is left, and it commits or rolls
/// back as the user says. A read that fails (here the role may not read `pg_enum`) is rolled
/// back to its savepoint, and the transaction goes on unaborted, the type as text.
#[test]
#[ignore = "needs Docker; see the file header"]
fn an_enum_made_in_the_open_transaction_gets_its_order() {
    use common::{orders_of, pin_on_tab, told_orders};
    use kvero_core::collate::Order;
    use kvero_core::driver::TextRules;
    let rig = Rig::start(&[PgTls::Off]);
    rig.psql(0, "CREATE ROLE plain; GRANT CREATE ON SCHEMA public TO plain;");
    let mut h = engine(&rig, vec![rig.direct("pg", 0)], |_| {});
    h.open(1, "pg");
    h.open(2, LOCAL_CONNECTION_ID);
    let ok = |h: &mut Harness, sql: &str| {
        let o = h.run(1, sql, true);
        assert!(o.summary.error.is_none(), "{sql}: {:?}", o.summary.error);
        o
    };
    let low_mid_high = Order::enumeration(vec!["low".into(), "mid".into(), "high".into()], TextRules::EXACT);
    for end in ["COMMIT", "ROLLBACK"] {
        let (ty, table, pin) = (format!("feel_{end}"), format!("feelings_{end}"), format!("pinned_{end}"));
        ok(&mut h, "BEGIN");
        ok(&mut h, &format!("CREATE TYPE {ty} AS ENUM ('low', 'mid', 'high')"));
        ok(&mut h, &format!("CREATE TABLE {table} (id int, v {ty}); INSERT INTO {table} VALUES (1, 'high'), (2, 'low'), (3, 'mid'), (4, NULL)"));
        // The grid of a run in the transaction.
        ok(&mut h, &format!("SELECT id, v FROM {table} ORDER BY id"));
        let run = h.last_run[&1];
        assert_eq!(orders_of(&mut h, 1, run, 0), vec![None, Some(low_mid_high.clone())], "{end}");
        // A pin on the tab.
        assert_eq!(pin_on_tab(&mut h, &pin, "pg", &format!("SELECT id, v FROM {table}"), 1), JobEnd::Done(4));
        let declared = h.run(2, &format!("SELECT sql FROM sqlite_master WHERE name = '{pin}'"), false).text(0, 0, 0);
        assert!(declared.contains("ENUM TEXT COLLATE enum_"), "{declared}");
        let sorted = h.run(2, &format!("SELECT group_concat(v, ' ') FROM (SELECT v FROM {pin} WHERE v IS NOT NULL ORDER BY v)"), false);
        assert_eq!(sorted.text(0, 0, 0), "low mid high");
        // The transaction goes on, unaborted, its rows there, with no savepoint of the engine's
        // left in it: going back to one is refused (which aborts the transaction, so only before
        // the rollback).
        assert_eq!(ok(&mut h, &format!("SELECT count(*) FROM {table}")).text(0, 0, 0), "4");
        if end == "ROLLBACK" {
            let o = h.run(1, "ROLLBACK TO SAVEPOINT kvero_type_lookup", false);
            assert!(o.summary.error.as_ref().is_some_and(|e| e.message.contains("does not exist")), "{:?}", o.summary.error);
        }
        ok(&mut h, end);
        let kept = ok(&mut h, &format!("SELECT to_regtype('{ty}') IS NOT NULL")).text(0, 0, 0);
        assert_eq!(kept, if end == "COMMIT" { "true" } else { "false" }, "{end}");
    }
    // Committed, the type is one the schema session sees.
    ok(&mut h, "SELECT v FROM feelings_COMMIT");
    let run = h.last_run[&1];
    assert_eq!(orders_of(&mut h, 1, run, 0), vec![Some(low_mid_high)]);

    // A read that fails: under a role that may not read `pg_enum`.
    rig.psql(0, "REVOKE SELECT ON pg_catalog.pg_enum FROM PUBLIC");
    ok(&mut h, "BEGIN");
    ok(&mut h, "SET ROLE plain");
    ok(&mut h, "CREATE TYPE hidden AS ENUM ('b', 'a'); CREATE TABLE hiding (v hidden); INSERT INTO hiding VALUES ('a'), ('b')");
    ok(&mut h, "SELECT v FROM hiding");
    let run = h.last_run[&1];
    assert_eq!(pin_on_tab(&mut h, "hiding", "pg", "SELECT v FROM hiding", 1), JobEnd::Done(2));
    assert!(!told_orders(&h, 1, run), "nothing was read");
    let declared = h.run(2, "SELECT sql FROM sqlite_master WHERE name = 'hiding'", false).text(0, 0, 0);
    assert!(!declared.contains("ENUM"), "{declared}");
    assert_eq!(ok(&mut h, "SELECT count(*) FROM hiding").text(0, 0, 0), "2");
    // Allowed again, the same transaction's next run reads it: the read above was tried, and
    // failed.
    rig.psql(0, "GRANT SELECT ON pg_catalog.pg_enum TO PUBLIC");
    ok(&mut h, "SELECT v FROM hiding");
    let run = h.last_run[&1];
    let b_a = Order::enumeration(vec!["b".into(), "a".into()], TextRules::EXACT);
    assert_eq!(orders_of(&mut h, 1, run, 0), vec![Some(b_a)]);
    ok(&mut h, "ROLLBACK");
    assert_eq!(ok(&mut h, "SELECT current_user = session_user").text(0, 0, 0), "true");
}

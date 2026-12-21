//! The SQL of Query Store (PLAN-QUERY-STORE.md, appendix), each text as one template, newest
//! server first: [`super::fill`] puts in the database (`{db}` quoted as a name, `{name}` as a
//! string) and the numbers, and takes out what an older server does not have. Every text names
//! its database, as a tab's session may be in another one.

/// The load of the server, interval by interval.
pub(super) const LOAD: &str = r#"SELECT i.start_time, SUM(rs.avg_duration * rs.count_executions) / 1e6 AS duration_s,
       SUM(rs.avg_cpu_time * rs.count_executions) / 1e6 AS cpu_s
FROM {db}.sys.query_store_runtime_stats AS rs
JOIN {db}.sys.query_store_runtime_stats_interval AS i ON i.runtime_stats_interval_id = rs.runtime_stats_interval_id
WHERE i.end_time > DATEADD(hour, -24, SYSDATETIMEOFFSET())
GROUP BY i.start_time
ORDER BY i.start_time
-- render timechart with (title="Query time and CPU per interval, seconds")"#;

/// The eight queries with the most time, interval by interval, and all others together.
pub(super) const LOAD_BY_QUERY: &str = r#"WITH s AS (
    SELECT i.start_time, COALESCE(v.parent_query_id, p.query_id) AS query_id, SUM(rs.avg_duration * rs.count_executions) / 1e6 AS seconds
    FROM {db}.sys.query_store_runtime_stats AS rs
    JOIN {db}.sys.query_store_runtime_stats_interval AS i ON i.runtime_stats_interval_id = rs.runtime_stats_interval_id
    JOIN {db}.sys.query_store_plan AS p ON p.plan_id = rs.plan_id
    LEFT JOIN (SELECT DISTINCT query_variant_query_id, parent_query_id FROM {db}.sys.query_store_query_variant) AS v ON v.query_variant_query_id = p.query_id
    WHERE i.end_time > DATEADD(hour, -24, SYSDATETIMEOFFSET())
    GROUP BY i.start_time, COALESCE(v.parent_query_id, p.query_id)
), top_queries AS (
    SELECT TOP (8) query_id FROM s GROUP BY query_id ORDER BY SUM(seconds) DESC
)
SELECT s.start_time, COALESCE('query ' + CAST(t.query_id AS varchar(20)), 'all others') AS query, SUM(s.seconds) AS seconds
FROM s LEFT JOIN top_queries AS t ON t.query_id = s.query_id
GROUP BY s.start_time, t.query_id
ORDER BY s.start_time, CASE WHEN t.query_id IS NULL THEN 1 ELSE 0 END, t.query_id
-- render columnchart with (kind=stacked, title="Query time by query, seconds")"#;

/// The load of each replica group, interval by interval: what the secondaries ran is in the
/// primary's store too, with a group of its own, and every other preset adds it in.
pub(super) const LOAD_BY_REPLICA: &str = r#"SELECT i.start_time, {replica rs} AS replica, SUM(rs.avg_duration * rs.count_executions) / 1e6 AS seconds
FROM {db}.sys.query_store_runtime_stats AS rs
JOIN {db}.sys.query_store_runtime_stats_interval AS i ON i.runtime_stats_interval_id = rs.runtime_stats_interval_id
WHERE i.end_time > DATEADD(hour, -24, SYSDATETIMEOFFSET())
GROUP BY i.start_time, rs.replica_group_id
ORDER BY i.start_time, rs.replica_group_id
-- render columnchart with (kind=stacked, title="Query time by replica, seconds")"#;

/// The queries by the time they took in all; the other three lists of the kind change its order
/// only ([`super::Preset::SlowestByCpu`] and the two after it). Where replicas are told apart, the
/// share of each query's time that ran on secondaries.
pub(super) const SLOWEST: &str = r#"WITH s AS (
    SELECT COALESCE(v.parent_query_id, p.query_id) AS query_id, SUM(rs.count_executions) AS runs, SUM(rs.avg_duration * rs.count_executions) / 1000 AS total_ms,
           SUM(rs.avg_cpu_time * rs.count_executions) / 1000 AS cpu_ms, SUM(rs.avg_logical_io_reads * rs.count_executions) AS pages,
           SUM(CASE WHEN rs.replica_group_id > 1 THEN rs.avg_duration * rs.count_executions ELSE 0 END) / 1000 AS secondaries_ms,
           MAX(rs.max_duration) / 1000.0 AS max_ms, COUNT(DISTINCT p.plan_id) AS plans, MAX(rs.last_execution_time) AS last_run
    FROM {db}.sys.query_store_runtime_stats AS rs
    JOIN {db}.sys.query_store_runtime_stats_interval AS i ON i.runtime_stats_interval_id = rs.runtime_stats_interval_id
    JOIN {db}.sys.query_store_plan AS p ON p.plan_id = rs.plan_id
    LEFT JOIN (SELECT DISTINCT query_variant_query_id, parent_query_id FROM {db}.sys.query_store_query_variant) AS v ON v.query_variant_query_id = p.query_id
    WHERE i.end_time > DATEADD(hour, -24, SYSDATETIMEOFFSET())
    GROUP BY COALESCE(v.parent_query_id, p.query_id)
)
SELECT TOP (50) s.query_id, CAST(s.total_ms AS decimal(18, 1)) AS total_ms,
       CAST(100 * s.total_ms / NULLIF(SUM(s.total_ms) OVER (), 0) AS decimal(5, 1)) AS percent_of_all,
       CAST(s.total_ms / s.runs AS decimal(18, 2)) AS avg_ms, CAST(s.max_ms AS decimal(18, 1)) AS max_ms, s.runs,
       CAST(s.cpu_ms AS decimal(18, 1)) AS cpu_ms, CAST(s.pages AS bigint) AS pages_read, s.plans, s.last_run,
       CAST(100 * s.secondaries_ms / NULLIF(s.total_ms, 0) AS decimal(5, 1)) AS percent_on_secondaries,
       CASE WHEN q.object_id <> 0 THEN COALESCE(OBJECT_SCHEMA_NAME(q.object_id, DB_ID({name})) + '.' + OBJECT_NAME(q.object_id, DB_ID({name})),
                                                'object ' + CAST(q.object_id AS varchar(20))) END AS module,
       t.query_sql_text
FROM s
JOIN {db}.sys.query_store_query AS q ON q.query_id = s.query_id
JOIN {db}.sys.query_store_query_text AS t ON t.query_text_id = q.query_text_id
WHERE q.is_internal_query = 0 AND t.query_sql_text NOT LIKE '%sys.%query[_]store[_]%'
ORDER BY s.total_ms DESC"#;

/// The newest intervals against the seven days before, by the time lost. Runs the client gave up
/// on count as new ones: a query that now ends in a timeout is the worst of all, and no list of
/// finished runs would have it. Less than 20 % slower is left out.
pub(super) const SLOWER: &str = r#"WITH s AS (
    SELECT COALESCE(v.parent_query_id, p.query_id) AS query_id,
           SUM(CASE WHEN w.recent = 0 AND rs.execution_type = 0 THEN rs.count_executions ELSE 0 END) AS old_runs,
           SUM(CASE WHEN w.recent = 0 AND rs.execution_type = 0 THEN rs.avg_duration * rs.count_executions ELSE 0 END) / 1000 AS old_ms,
           SUM(CASE WHEN w.recent = 1 THEN rs.count_executions ELSE 0 END) AS new_runs,
           SUM(CASE WHEN w.recent = 1 THEN rs.avg_duration * rs.count_executions ELSE 0 END) / 1000 AS new_ms,
           SUM(CASE WHEN w.recent = 1 AND rs.execution_type = 3 THEN rs.count_executions ELSE 0 END) AS given_up
    FROM {db}.sys.query_store_runtime_stats AS rs
    JOIN {db}.sys.query_store_runtime_stats_interval AS i ON i.runtime_stats_interval_id = rs.runtime_stats_interval_id
    JOIN {db}.sys.query_store_plan AS p ON p.plan_id = rs.plan_id
    LEFT JOIN (SELECT DISTINCT query_variant_query_id, parent_query_id FROM {db}.sys.query_store_query_variant) AS v ON v.query_variant_query_id = p.query_id
    CROSS APPLY (SELECT CASE WHEN i.end_time > DATEADD(hour, -2, SYSDATETIMEOFFSET()) THEN 1 ELSE 0 END AS recent) AS w
    WHERE i.end_time > DATEADD(day, -7, SYSDATETIMEOFFSET()) AND rs.execution_type IN (0, 3)
    GROUP BY COALESCE(v.parent_query_id, p.query_id)
), a AS (
    SELECT query_id, old_ms / NULLIF(old_runs, 0) AS before_ms, new_ms / NULLIF(new_runs, 0) AS now_ms, new_ms, new_runs, given_up FROM s
)
SELECT TOP (50) a.query_id, CAST(a.before_ms AS decimal(18, 2)) AS before_ms, CAST(a.now_ms AS decimal(18, 2)) AS now_ms,
       CAST(a.now_ms / NULLIF(a.before_ms, 0) AS decimal(18, 1)) AS times_slower,
       CAST(a.new_ms - a.new_runs * a.before_ms AS decimal(18, 1)) AS extra_ms, a.new_runs AS runs, a.given_up, t.query_sql_text
FROM a
JOIN {db}.sys.query_store_query AS q ON q.query_id = a.query_id
JOIN {db}.sys.query_store_query_text AS t ON t.query_text_id = q.query_text_id
WHERE a.now_ms > 1.2 * a.before_ms AND q.is_internal_query = 0 AND t.query_sql_text NOT LIKE '%sys.%query[_]store[_]%'
ORDER BY extra_ms DESC"#;

/// Queries with several plans, by the time the best plan would have saved.
pub(super) const MORE_THAN_ONE_PLAN: &str = r#"WITH s AS (
    SELECT COALESCE(v.parent_query_id, p.query_id) AS query_id, p.plan_id,
           SUM(rs.avg_duration * rs.count_executions) / SUM(rs.count_executions) / 1000 AS avg_ms, SUM(rs.count_executions) AS runs
    FROM {db}.sys.query_store_runtime_stats AS rs
    JOIN {db}.sys.query_store_runtime_stats_interval AS i ON i.runtime_stats_interval_id = rs.runtime_stats_interval_id
    JOIN {db}.sys.query_store_plan AS p ON p.plan_id = rs.plan_id
    LEFT JOIN (SELECT DISTINCT query_variant_query_id, parent_query_id FROM {db}.sys.query_store_query_variant) AS v ON v.query_variant_query_id = p.query_id
    WHERE i.end_time > DATEADD(hour, -24, SYSDATETIMEOFFSET()) AND rs.execution_type IN (0, 3)
    GROUP BY COALESCE(v.parent_query_id, p.query_id), p.plan_id
), g AS (
    SELECT query_id, COUNT(*) AS plans, MIN(avg_ms) AS best, MAX(avg_ms) AS worst, SUM(runs) AS runs, SUM(avg_ms * runs) AS total
    FROM s GROUP BY query_id HAVING COUNT(*) > 1
)
SELECT TOP (50) g.query_id, g.plans, CAST(g.best AS decimal(18, 2)) AS best_plan_ms, CAST(g.worst AS decimal(18, 2)) AS worst_plan_ms,
       CAST(g.worst / NULLIF(g.best, 0) AS decimal(18, 1)) AS times, g.runs, CAST(g.total - g.runs * g.best AS decimal(18, 1)) AS lost_ms, t.query_sql_text
FROM g
JOIN {db}.sys.query_store_query AS q ON q.query_id = g.query_id
JOIN {db}.sys.query_store_query_text AS t ON t.query_text_id = q.query_text_id
WHERE q.is_internal_query = 0 AND t.query_sql_text NOT LIKE '%sys.%query[_]store[_]%'
ORDER BY lost_ms DESC"#;

/// Queries whose longest run took at least three times the average.
pub(super) const SOMETIMES_SLOW: &str = r#"WITH s AS (
    SELECT COALESCE(v.parent_query_id, p.query_id) AS query_id, SUM(rs.count_executions) AS runs,
           SUM(rs.avg_duration * rs.count_executions) / SUM(rs.count_executions) / 1000 AS avg_ms, MAX(rs.max_duration) / 1000.0 AS max_ms
    FROM {db}.sys.query_store_runtime_stats AS rs
    JOIN {db}.sys.query_store_runtime_stats_interval AS i ON i.runtime_stats_interval_id = rs.runtime_stats_interval_id
    JOIN {db}.sys.query_store_plan AS p ON p.plan_id = rs.plan_id
    LEFT JOIN (SELECT DISTINCT query_variant_query_id, parent_query_id FROM {db}.sys.query_store_query_variant) AS v ON v.query_variant_query_id = p.query_id
    WHERE i.end_time > DATEADD(hour, -24, SYSDATETIMEOFFSET()) AND rs.execution_type IN (0, 3)
    GROUP BY COALESCE(v.parent_query_id, p.query_id)
)
SELECT TOP (50) s.query_id, s.runs, CAST(s.avg_ms AS decimal(18, 2)) AS avg_ms, CAST(s.max_ms AS decimal(18, 1)) AS max_ms,
       CAST(s.max_ms / NULLIF(s.avg_ms, 0) AS decimal(18, 1)) AS times, t.query_sql_text
FROM s
JOIN {db}.sys.query_store_query AS q ON q.query_id = s.query_id
JOIN {db}.sys.query_store_query_text AS t ON t.query_text_id = q.query_text_id
WHERE s.runs >= 5 AND s.max_ms >= 3 * s.avg_ms AND q.is_internal_query = 0 AND t.query_sql_text NOT LIKE '%sys.%query[_]store[_]%'
ORDER BY s.max_ms - s.avg_ms DESC"#;

/// What the queries wait for, interval by interval. Waits are added over all threads, so one
/// parallel query would fill the chart with its own threads waiting for each other: that
/// category is left out.
pub(super) const WAITS: &str = r#"SELECT i.start_time, w.wait_category_desc AS wait, SUM(w.total_query_wait_time_ms) / 1000.0 AS seconds
FROM {db}.sys.query_store_wait_stats AS w
JOIN {db}.sys.query_store_runtime_stats_interval AS i ON i.runtime_stats_interval_id = w.runtime_stats_interval_id
WHERE i.end_time > DATEADD(hour, -24, SYSDATETIMEOFFSET()) AND w.wait_category_desc <> 'Parallelism'
GROUP BY i.start_time, w.wait_category_desc
ORDER BY i.start_time
-- render columnchart with (kind=stacked, title="Waiting time of all threads together, without Parallelism, seconds")"#;

/// The longest waits by query and category.
pub(super) const WAIT_LONGEST: &str = r#"WITH s AS (
    SELECT COALESCE(v.parent_query_id, p.query_id) AS query_id, w.wait_category_desc AS wait, SUM(w.total_query_wait_time_ms) AS wait_ms
    FROM {db}.sys.query_store_wait_stats AS w
    JOIN {db}.sys.query_store_runtime_stats_interval AS i ON i.runtime_stats_interval_id = w.runtime_stats_interval_id
    JOIN {db}.sys.query_store_plan AS p ON p.plan_id = w.plan_id
    LEFT JOIN (SELECT DISTINCT query_variant_query_id, parent_query_id FROM {db}.sys.query_store_query_variant) AS v ON v.query_variant_query_id = p.query_id
    WHERE i.end_time > DATEADD(hour, -24, SYSDATETIMEOFFSET())
    GROUP BY COALESCE(v.parent_query_id, p.query_id), w.wait_category_desc
)
SELECT TOP (50) s.query_id, s.wait, s.wait_ms AS wait_ms_all_threads, t.query_sql_text
FROM s
JOIN {db}.sys.query_store_query AS q ON q.query_id = s.query_id
JOIN {db}.sys.query_store_query_text AS t ON t.query_text_id = q.query_text_id
WHERE q.is_internal_query = 0 AND t.query_sql_text NOT LIKE '%sys.%query[_]store[_]%'
ORDER BY s.wait_ms DESC"#;

/// Runs the client gave up on, and runs that failed.
pub(super) const FAILED: &str = r#"WITH s AS (
    SELECT COALESCE(v.parent_query_id, p.query_id) AS query_id, rs.execution_type_desc AS ended, SUM(rs.count_executions) AS times,
           MAX(rs.max_duration) / 1000.0 AS longest_ms, MAX(rs.last_execution_time) AS last_time
    FROM {db}.sys.query_store_runtime_stats AS rs
    JOIN {db}.sys.query_store_runtime_stats_interval AS i ON i.runtime_stats_interval_id = rs.runtime_stats_interval_id
    JOIN {db}.sys.query_store_plan AS p ON p.plan_id = rs.plan_id
    LEFT JOIN (SELECT DISTINCT query_variant_query_id, parent_query_id FROM {db}.sys.query_store_query_variant) AS v ON v.query_variant_query_id = p.query_id
    WHERE rs.execution_type <> 0 AND i.end_time > DATEADD(hour, -24, SYSDATETIMEOFFSET())
    GROUP BY COALESCE(v.parent_query_id, p.query_id), rs.execution_type_desc
)
SELECT TOP (50) s.query_id, s.ended, s.times, CAST(s.longest_ms AS decimal(18, 1)) AS longest_ms, s.last_time, t.query_sql_text
FROM s
JOIN {db}.sys.query_store_query AS q ON q.query_id = s.query_id
JOIN {db}.sys.query_store_query_text AS t ON t.query_text_id = q.query_text_id
WHERE q.is_internal_query = 0 AND t.query_sql_text NOT LIKE '%sys.%query[_]store[_]%'
ORDER BY s.times DESC"#;

/// Queries new in the range. One of the same shape and module that is older means an old query
/// with a new value in it, so it is left out.
pub(super) const FIRST_SEEN: &str = r#"WITH s AS (
    SELECT COALESCE(v.parent_query_id, p.query_id) AS query_id, SUM(rs.count_executions) AS runs, SUM(rs.avg_duration * rs.count_executions) / 1000 AS total_ms
    FROM {db}.sys.query_store_runtime_stats AS rs
    JOIN {db}.sys.query_store_runtime_stats_interval AS i ON i.runtime_stats_interval_id = rs.runtime_stats_interval_id
    JOIN {db}.sys.query_store_plan AS p ON p.plan_id = rs.plan_id
    LEFT JOIN (SELECT DISTINCT query_variant_query_id, parent_query_id FROM {db}.sys.query_store_query_variant) AS v ON v.query_variant_query_id = p.query_id
    WHERE i.end_time > DATEADD(hour, -24, SYSDATETIMEOFFSET())
    GROUP BY COALESCE(v.parent_query_id, p.query_id)
)
SELECT TOP (50) q.query_id, q.initial_compile_start_time AS first_seen, s.runs, CAST(s.total_ms AS decimal(18, 1)) AS total_ms, t.query_sql_text
FROM s
JOIN {db}.sys.query_store_query AS q ON q.query_id = s.query_id
JOIN {db}.sys.query_store_query_text AS t ON t.query_text_id = q.query_text_id
WHERE q.initial_compile_start_time > DATEADD(hour, -24, SYSDATETIMEOFFSET())
  AND q.is_internal_query = 0 AND t.query_sql_text NOT LIKE '%sys.%query[_]store[_]%'
  AND NOT EXISTS (SELECT 1 FROM {db}.sys.query_store_query AS o WHERE o.query_hash = q.query_hash AND o.object_id = q.object_id
                  AND o.initial_compile_start_time <= DATEADD(hour, -24, SYSDATETIMEOFFSET()))
ORDER BY s.total_ms DESC"#;

/// Queries of one shape under many texts, which should have parameters.
pub(super) const MANY_TEXTS: &str = r#"-- With capture mode AUTO Query Store leaves out most texts that ran only once or twice.
SELECT TOP (50) CONVERT(varchar(18), g.query_hash, 1) AS query_hash, g.texts, g.example_query_id AS query_id, t.query_sql_text AS example
FROM (SELECT q.query_hash, COUNT(DISTINCT q.query_text_id) AS texts, MAX(q.query_id) AS example_query_id
      FROM {db}.sys.query_store_query AS q
      WHERE q.object_id = 0 AND q.is_internal_query = 0 AND q.query_parameterization_type = 0
      GROUP BY q.query_hash HAVING COUNT(DISTINCT q.query_text_id) > 1) AS g
JOIN {db}.sys.query_store_query AS q ON q.query_id = g.example_query_id
JOIN {db}.sys.query_store_query_text AS t ON t.query_text_id = q.query_text_id
WHERE t.query_sql_text NOT LIKE '%sys.%query[_]store[_]%'
ORDER BY g.texts DESC"#;

/// Plans that are forced, and whether that still works. A plan forced for the secondaries only
/// is not `is_forced_plan` (measured); [`FORCED_BY_REPLICA`] has it.
pub(super) const FORCED: &str = r#"SELECT p.query_id, p.plan_id, p.is_forced_plan AS forced, p.plan_forcing_type_desc AS forced_by, p.force_failure_count AS failures,
       p.last_force_failure_reason_desc AS last_failure, p.last_execution_time AS last_run, t.query_sql_text
FROM {db}.sys.query_store_plan AS p
JOIN {db}.sys.query_store_query AS q ON q.query_id = p.query_id
JOIN {db}.sys.query_store_query_text AS t ON t.query_text_id = q.query_text_id
WHERE p.is_forced_plan = 1
ORDER BY p.force_failure_count DESC"#;

/// Plans that are forced, a row per replica group they are forced for (2022). Forcing from
/// before the database knew groups has no location: it is the primary's. The failures are
/// the plan's, as the store counts them.
pub(super) const FORCED_BY_REPLICA: &str = r#"SELECT p.query_id, p.plan_id, {replica f} AS replica, CAST(1 AS bit) AS forced,
       COALESCE(f.plan_forcing_type_desc, p.plan_forcing_type_desc) AS forced_by, p.force_failure_count AS failures,
       p.last_force_failure_reason_desc AS last_failure, p.last_execution_time AS last_run, t.query_sql_text
FROM {db}.sys.query_store_plan AS p
JOIN {db}.sys.query_store_query AS q ON q.query_id = p.query_id
JOIN {db}.sys.query_store_query_text AS t ON t.query_text_id = q.query_text_id
CROSS APPLY (SELECT l.replica_group_id, l.plan_forcing_type_desc FROM {db}.sys.query_store_plan_forcing_locations AS l WHERE l.plan_id = p.plan_id
             UNION ALL
             SELECT 1, NULL WHERE p.is_forced_plan = 1
               AND NOT EXISTS (SELECT 1 FROM {db}.sys.query_store_plan_forcing_locations AS o WHERE o.plan_id = p.plan_id AND o.replica_group_id = 1)) AS f
ORDER BY p.force_failure_count DESC, p.query_id, f.replica_group_id"#;

/// State, size and reach of the store.
pub(super) const RECORDING: &str = r#"SELECT actual_state_desc AS state, desired_state_desc AS wanted, readonly_reason,
       current_storage_size_mb AS used_mb, max_storage_size_mb AS max_mb, query_capture_mode_desc AS capture,
       interval_length_minutes AS interval_min, stale_query_threshold_days AS kept_days,
       (SELECT MIN(start_time) FROM {db}.sys.query_store_runtime_stats_interval) AS oldest
FROM {db}.sys.database_query_store_options"#;

/// One query's average duration, a line per plan; where replicas are told apart, per plan and
/// replica group, as one plan serves them all.
pub(super) const HISTORY: &str = r#"SELECT i.start_time, 'plan ' + CAST(p.plan_id AS varchar(20))
       + CASE rs.replica_group_id WHEN 1 THEN '' ELSE ', ' + {replica rs} END
       AS plan_name, SUM(rs.avg_duration * rs.count_executions) / SUM(rs.count_executions) / 1000 AS avg_ms
FROM {db}.sys.query_store_runtime_stats AS rs
JOIN {db}.sys.query_store_runtime_stats_interval AS i ON i.runtime_stats_interval_id = rs.runtime_stats_interval_id
JOIN {db}.sys.query_store_plan AS p ON p.plan_id = rs.plan_id
WHERE i.end_time > DATEADD(day, -7, SYSDATETIMEOFFSET())
  AND p.query_id IN (
      SELECT query_variant_query_id FROM {db}.sys.query_store_query_variant WHERE parent_query_id = {query} UNION ALL
      SELECT {query})
GROUP BY i.start_time, p.plan_id
       , rs.replica_group_id
ORDER BY i.start_time
-- render timechart with (title="Average duration by plan, ms")"#;

/// One query's plans, and what each did.
pub(super) const PLANS: &str = r#"SELECT p.query_id, p.plan_id, SUM(rs.count_executions) AS runs,
       CAST(SUM(rs.avg_duration * rs.count_executions) / SUM(rs.count_executions) / 1000 AS decimal(18, 2)) AS avg_ms,
       CAST(MAX(rs.max_duration) / 1000.0 AS decimal(18, 1)) AS max_ms, p.is_forced_plan AS forced, p.is_parallel_plan AS parallel,
       MIN(rs.first_execution_time) AS first_run, MAX(rs.last_execution_time) AS last_run, p.query_plan
FROM {db}.sys.query_store_plan AS p
JOIN {db}.sys.query_store_runtime_stats AS rs ON rs.plan_id = p.plan_id
WHERE p.query_id IN (
      SELECT query_variant_query_id FROM {db}.sys.query_store_query_variant WHERE parent_query_id = {query} UNION ALL
      SELECT {query})
GROUP BY p.query_id, p.plan_id, p.is_forced_plan, p.is_parallel_plan, p.query_plan
ORDER BY avg_ms"#;

/// One query's plans, a row per plan and replica group (2022): what each did there, and whether
/// it is forced there. One plan serves every replica, and forcing is for one group at a time.
pub(super) const PLANS_BY_REPLICA: &str = r#"SELECT p.query_id, p.plan_id, {replica rs} AS replica, SUM(rs.count_executions) AS runs,
       CAST(SUM(rs.avg_duration * rs.count_executions) / SUM(rs.count_executions) / 1000 AS decimal(18, 2)) AS avg_ms,
       CAST(MAX(rs.max_duration) / 1000.0 AS decimal(18, 1)) AS max_ms,
       CAST(CASE WHEN EXISTS (SELECT 1 FROM {db}.sys.query_store_plan_forcing_locations AS f WHERE f.plan_id = p.plan_id AND f.replica_group_id = rs.replica_group_id)
                   OR (rs.replica_group_id = 1 AND p.is_forced_plan = 1) THEN 1 ELSE 0 END AS bit) AS forced,
       p.is_parallel_plan AS parallel, MIN(rs.first_execution_time) AS first_run, MAX(rs.last_execution_time) AS last_run, p.query_plan
FROM {db}.sys.query_store_plan AS p
JOIN {db}.sys.query_store_runtime_stats AS rs ON rs.plan_id = p.plan_id
WHERE p.query_id IN (
      SELECT query_variant_query_id FROM {db}.sys.query_store_query_variant WHERE parent_query_id = {query} UNION ALL
      SELECT {query})
GROUP BY p.query_id, p.plan_id, rs.replica_group_id, p.is_forced_plan, p.is_parallel_plan, p.query_plan
ORDER BY avg_ms"#;

/// The requests that run, each with its session and its Query Store query. The statement's handle
/// alone is not enough for that: a statement in two procedures and in a batch of its own is three
/// queries with one handle, so the context settings, the procedure and the batch are compared too.
/// `sys.dm_exec_requests` shows a login without the right to see others its own session and no
/// error; the connections, texts and waiting tasks read here are refused instead, which tells
/// "nobody runs it" from "you may not see it".
/// A variant's run is told as the query it is a variant of.
pub(super) const WHO: &str = r#"SELECT s.login_name, s.original_login_name, s.host_name, s.program_name, c.client_net_address AS address,
       CONVERT(varchar(128), s.context_info) AS context_info, r.session_id, r.total_elapsed_time AS request_ms,
       COALESCE(w.wait_type, r.wait_type) AS wait_type, COALESCE(w.blocking_session_id, NULLIF(r.blocking_session_id, 0)) AS blocking_session,
       b.login_name AS blocked_by, b.program_name AS blocked_by_program, q.query_id,
       SUBSTRING(t.text, r.statement_start_offset / 2 + 1,
                 CASE WHEN r.statement_end_offset = -1 THEN 8000 ELSE (r.statement_end_offset - r.statement_start_offset) / 2 + 1 END) AS statement,
       t.text AS batch
FROM sys.dm_exec_requests AS r
JOIN sys.dm_exec_sessions AS s ON s.session_id = r.session_id
LEFT JOIN sys.dm_exec_connections AS c ON c.session_id = r.session_id AND c.parent_connection_id IS NULL
OUTER APPLY (SELECT TOP (1) o.blocking_session_id, o.wait_type
             FROM sys.dm_os_waiting_tasks AS o
             WHERE o.session_id = r.session_id AND o.blocking_session_id IS NOT NULL AND o.blocking_session_id <> o.session_id
             ORDER BY o.wait_duration_ms DESC) AS w
LEFT JOIN sys.dm_exec_sessions AS b ON b.session_id = COALESCE(w.blocking_session_id, NULLIF(r.blocking_session_id, 0))
OUTER APPLY sys.dm_exec_sql_text(r.sql_handle) AS t
OUTER APPLY (SELECT TOP (1) COALESCE(v.parent_query_id, k.query_id) AS query_id
             FROM {db}.sys.query_store_query_text AS qt
             JOIN {db}.sys.query_store_query AS k ON k.query_text_id = qt.query_text_id
             LEFT JOIN {db}.sys.query_store_query_variant AS v ON v.query_variant_query_id = k.query_id
             WHERE qt.statement_sql_handle = r.statement_sql_handle AND k.context_settings_id = r.statement_context_id
               AND k.object_id = COALESCE(t.objectid, 0) AND (k.batch_sql_handle IS NULL OR k.batch_sql_handle = r.sql_handle)
             ORDER BY k.last_execution_time DESC) AS q
WHERE s.is_user_process = 1 AND r.session_id <> @@SPID AND r.database_id = DB_ID({name})
ORDER BY r.total_elapsed_time DESC"#;

/// Sessions whose last batch is the one this query was compiled from: who may have run it.
pub(super) const LAST_SESSIONS: &str = r#"SELECT s.login_name, s.host_name, s.program_name, s.status, s.last_request_end_time AS ended_server_time
FROM sys.dm_exec_connections AS c
JOIN sys.dm_exec_sessions AS s ON s.session_id = c.session_id
JOIN {db}.sys.query_store_query AS q ON q.last_compile_batch_sql_handle = c.most_recent_sql_handle
WHERE q.query_id = {query} AND s.session_id <> @@SPID AND s.database_id = DB_ID({name})
ORDER BY s.last_request_end_time DESC"#;

/// The store's state, the server's version and this login's rights, which every login may ask.
/// A right the version does not know gives NULL, so the new name is asked for and then the old.
pub(super) const STATE: &str = r#"SELECT o.actual_state_desc AS state, o.desired_state_desc AS wanted, o.readonly_reason, o.current_storage_size_mb AS used_mb, o.max_storage_size_mb AS max_mb,
       o.query_capture_mode_desc AS capture, o.stale_query_threshold_days AS kept_days,
       CONVERT(int, SERVERPROPERTY('ProductMajorVersion')) AS version, CONVERT(int, SERVERPROPERTY('EngineEdition')) AS edition,
       COALESCE(HAS_PERMS_BY_NAME(QUOTENAME({name}), 'DATABASE', 'VIEW DATABASE PERFORMANCE STATE'),
                HAS_PERMS_BY_NAME(QUOTENAME({name}), 'DATABASE', 'VIEW DATABASE STATE')) AS may_read,
       COALESCE(HAS_PERMS_BY_NAME(NULL, NULL, 'VIEW SERVER PERFORMANCE STATE'),
                HAS_PERMS_BY_NAME(NULL, NULL, 'VIEW SERVER STATE')) AS may_see_others,
       o.interval_length_minutes AS interval_minutes
FROM {db}.sys.database_query_store_options AS o"#;

/// Which replica of an availability group this server is of the database: 0 where it is in none,
/// 1 the primary, 2 a secondary, which is read only (a database in a group cannot be set read only
/// on its primary), and nothing where the server does not say. Every login that sees the database
/// may ask it.
pub(super) const GROUP: &str = r#"SELECT CASE WHEN d.replica_id IS NULL THEN 0
            ELSE CASE CONVERT(nvarchar(128), DATABASEPROPERTYEX(d.name, 'Updateability')) WHEN N'READ_WRITE' THEN 1 WHEN N'READ_ONLY' THEN 2 END
       END AS role
FROM sys.databases AS d WHERE d.name = {name}"#;

/// How far back the store goes, in hours, and the end of its newest interval (its times are UTC);
/// refused without the right to read it.
pub(super) const REACH: &str = r#"SELECT DATEDIFF(hour, MIN(start_time), SYSDATETIMEOFFSET()) AS oldest_hours, CONVERT(varchar(16), MAX(end_time), 120) AS newest
FROM {db}.sys.query_store_runtime_stats_interval"#;

/// The query that number `{query}` belongs to: itself, or the one it is a variant of.
pub(super) const ITS_QUERY: &str =
    "COALESCE((SELECT TOP (1) v.parent_query_id FROM {db}.sys.query_store_query_variant AS v WHERE v.query_variant_query_id = {query}), {query})";

/// A query's hash and how many variants it has; a variant counts itself.
pub(super) const HASH: &str = r#"SELECT CONVERT(bigint, q.query_hash) AS query_hash
       , (SELECT COUNT(DISTINCT v.query_variant_query_id) FROM {db}.sys.query_store_query_variant AS v WHERE q.query_id IN (v.parent_query_id, v.query_variant_query_id)) AS variants
FROM {db}.sys.query_store_query AS q
WHERE q.query_id = {query}"#;

/// One look of a watch: the requests that run, the longest first, with the four values that tie
/// each to its Query Store query. It reads no Query Store, which costs the server far more.
pub(super) const SAMPLE: &str = r#"SELECT TOP (200) s.login_name, s.original_login_name, s.host_name, s.program_name, c.client_net_address AS address,
       CONVERT(varchar(128), s.context_info) AS context_info, r.session_id, r.total_elapsed_time AS request_ms,
       COALESCE(w.wait_type, r.wait_type) AS wait_type, b.login_name AS blocked_by,
       CONVERT(varchar(130), r.statement_sql_handle, 1) AS statement_sql_handle, r.statement_context_id,
       CONVERT(varchar(130), r.sql_handle, 1) AS sql_handle, t.objectid,
       SUBSTRING(t.text, r.statement_start_offset / 2 + 1,
                 CASE WHEN r.statement_end_offset = -1 THEN 4000 ELSE (r.statement_end_offset - r.statement_start_offset) / 2 + 1 END) AS statement
FROM sys.dm_exec_requests AS r
JOIN sys.dm_exec_sessions AS s ON s.session_id = r.session_id
LEFT JOIN sys.dm_exec_connections AS c ON c.session_id = r.session_id AND c.parent_connection_id IS NULL
OUTER APPLY (SELECT TOP (1) o.blocking_session_id, o.wait_type
             FROM sys.dm_os_waiting_tasks AS o
             WHERE o.session_id = r.session_id AND o.blocking_session_id IS NOT NULL AND o.blocking_session_id <> o.session_id
             ORDER BY o.wait_duration_ms DESC) AS w
LEFT JOIN sys.dm_exec_sessions AS b ON b.session_id = COALESCE(w.blocking_session_id, NULLIF(r.blocking_session_id, 0))
OUTER APPLY sys.dm_exec_sql_text(r.sql_handle) AS t
WHERE s.is_user_process = 1 AND r.session_id <> @@SPID AND r.database_id = DB_ID({name})
ORDER BY r.total_elapsed_time DESC"#;

/// The Query Store query of a statement a watch saw.
pub(super) const WHICH_QUERY: &str = r#"SELECT TOP (1) COALESCE(v.parent_query_id, k.query_id) AS query_id
FROM {db}.sys.query_store_query_text AS qt
JOIN {db}.sys.query_store_query AS k ON k.query_text_id = qt.query_text_id
LEFT JOIN {db}.sys.query_store_query_variant AS v ON v.query_variant_query_id = k.query_id
WHERE qt.statement_sql_handle = {statement_sql_handle} AND k.context_settings_id = {statement_context_id}
  AND k.object_id = {objectid} AND (k.batch_sql_handle IS NULL OR k.batch_sql_handle = {sql_handle})
ORDER BY k.last_execution_time DESC"#;

/// On Local: who ran it, minute by minute.
pub(super) const WATCHED_OVER_TIME: &str = r#"SELECT strftime('%Y-%m-%d %H:%M:00', time_utc) AS minute_utc, login, SUM(seconds) AS seconds
FROM {table}
GROUP BY minute_utc, login
ORDER BY minute_utc
-- render columnchart with (kind=stacked, title="Who ran it: seconds per minute, estimated")"#;

/// On Local: who ran it, in all.
pub(super) const WATCHED_IN_TOTAL: &str = r#"SELECT login, program, context, query_id, ROUND(SUM(seconds), 1) AS seconds_estimated,
       ROUND(100.0 * SUM(seconds) / SUM(SUM(seconds)) OVER (), 1) AS percent, COUNT(*) AS samples,
       MIN(time_utc) AS first_seen_utc, MAX(time_utc) AS last_seen_utc
FROM {table}
GROUP BY login, program, context, query_id
ORDER BY seconds_estimated DESC"#;

/// The event session that catches every run of one query, in the server's memory. `ON SERVER` is
/// `ON DATABASE` on Azure SQL Database. The login is the session's own: the event's `username`
/// would be the owner's in a procedure that runs as its owner.
pub(super) const CATCH: &str = r#"-- Catches every finished run of query {query} that takes at least 5 ms, with its login, computer and program.
-- 5000 is that time in microseconds: a lower one catches more runs, and costs the server more.
-- Runs that end in a timeout, are cancelled or fail raise no such event: Query Store counts those.
CREATE EVENT SESSION {session} ON SERVER
ADD EVENT sqlserver.sql_statement_completed (SET collect_statement = (0)
    ACTION (sqlserver.session_server_principal_name, sqlserver.client_hostname, sqlserver.client_app_name, sqlserver.context_info)
    WHERE sqlserver.database_name = {name} AND sqlserver.query_hash_signed = {hash} AND duration >= 5000),
ADD EVENT sqlserver.sp_statement_completed (SET collect_statement = (0), collect_object_name = (0)
    ACTION (sqlserver.session_server_principal_name, sqlserver.client_hostname, sqlserver.client_app_name, sqlserver.context_info)
    WHERE sqlserver.database_name = {name} AND sqlserver.query_hash_signed = {hash} AND duration >= 5000)
ADD TARGET package0.ring_buffer (SET max_memory = 1024, max_events_limit = 0)
WITH (MAX_DISPATCH_LATENCY = 5 SECONDS, EVENT_RETENTION_MODE = ALLOW_SINGLE_EVENT_LOSS);
ALTER EVENT SESSION {session} ON SERVER STATE = START;
-- "What was caught" in the menu of the query's row shows who ran it.
-- The session runs until it is dropped:
-- DROP EVENT SESSION {session} ON SERVER;"#;

/// What the event session of [`CATCH`] holds, by login. Read without the variable, the server
/// parses the whole buffer again for every event.
pub(super) const CAUGHT: &str = r#"-- This query and others of its shape. Of the runs seen, the newest are kept; cut = 1: the text read here was cut short.
DECLARE @d xml = (SELECT CAST(t.target_data AS xml) FROM sys.dm_xe_sessions AS s
                  JOIN sys.dm_xe_session_targets AS t ON t.event_session_address = s.address
                  WHERE s.name = {session_name});
SELECT e.login_name, e.program_name, e.host_name, e.context_info, COUNT(*) AS runs, SUM(e.us) / 1000.0 AS total_ms, MAX(e.us) / 1000.0 AS max_ms,
       @d.value('(/RingBufferTarget/@totalEventsProcessed)[1]', 'bigint') AS seen, @d.value('count(/RingBufferTarget/event)', 'bigint') AS kept,
       @d.value('(/RingBufferTarget/@truncated)[1]', 'int') AS cut
FROM (SELECT n.value('(action[@name="session_server_principal_name"]/value/text())[1]', 'nvarchar(128)') AS login_name,
             n.value('(action[@name="client_app_name"]/value/text())[1]', 'nvarchar(128)') AS program_name,
             n.value('(action[@name="client_hostname"]/value/text())[1]', 'nvarchar(128)') AS host_name,
             CONVERT(varchar(128), CONVERT(varbinary(128), n.value('(action[@name="context_info"]/value/text())[1]', 'varchar(256)'), 2)) AS context_info,
             n.value('(data[@name="duration"]/value/text())[1]', 'bigint') AS us
      FROM @d.nodes('/RingBufferTarget/event') AS v(n)) AS e
GROUP BY e.login_name, e.program_name, e.host_name, e.context_info
ORDER BY total_ms DESC"#;

/// Forces a plan, and stops that.
pub(super) const FORCE: &str = "EXEC {db}.sys.sp_query_store_force_plan @query_id = {query}, @plan_id = {plan}";
pub(super) const UNFORCE: &str = "EXEC {db}.sys.sp_query_store_unforce_plan @query_id = {query}, @plan_id = {plan}";

/// Switches the store on, for a database that has none.
pub(super) const SWITCH_ON: &str =
    "ALTER DATABASE {db} SET QUERY_STORE = ON (OPERATION_MODE = READ_WRITE, QUERY_CAPTURE_MODE = AUTO, MAX_STORAGE_SIZE_MB = 1000)";

/// Switches the store on for the secondary replicas, run on the primary.
pub(super) const SWITCH_ON_FOR_SECONDARY: &str = "ALTER DATABASE {db} FOR SECONDARY SET QUERY_STORE = ON (OPERATION_MODE = READ_WRITE)";

/// Lets a store that was set to read only record again.
pub(super) const RECORD: &str = "ALTER DATABASE {db} SET QUERY_STORE (OPERATION_MODE = READ_WRITE)";

/// Gives a full store more room.
pub(super) const MORE_ROOM: &str = "ALTER DATABASE {db} SET QUERY_STORE (OPERATION_MODE = READ_WRITE, MAX_STORAGE_SIZE_MB = {mb})";

/// The page's load (PLAN-QUERY-STORE.md section 15): the eight queries with the most of the
/// measure, column by column, and all others together. `{stats}` is the view the measure is in,
/// `{column}` the start of a row's column, `{amount}` the measure summed over a column's rows,
/// `{since}` where the range starts and `{also}` what else the rows must be.
pub(super) const PAGE_LOAD: &str = r#"WITH s AS (
    SELECT {column} AS start_time, COALESCE(v.parent_query_id, p.query_id) AS query_id, {amount} AS {y}
    FROM {db}.sys.{stats} AS rs
    JOIN {db}.sys.query_store_runtime_stats_interval AS i ON i.runtime_stats_interval_id = rs.runtime_stats_interval_id
    JOIN {db}.sys.query_store_plan AS p ON p.plan_id = rs.plan_id
    LEFT JOIN (SELECT DISTINCT query_variant_query_id, parent_query_id FROM {db}.sys.query_store_query_variant) AS v ON v.query_variant_query_id = p.query_id
    WHERE i.end_time > {since}{also}
    GROUP BY {column}, COALESCE(v.parent_query_id, p.query_id)
), top_queries AS (
    SELECT TOP (8) query_id FROM s GROUP BY query_id ORDER BY SUM({y}) DESC
)
SELECT s.start_time, COALESCE('query ' + CAST(t.query_id AS varchar(20)), 'all others') AS query, SUM(s.{y}) AS {y}
FROM s LEFT JOIN top_queries AS t ON t.query_id = s.query_id
GROUP BY s.start_time, t.query_id
ORDER BY s.start_time, CASE WHEN t.query_id IS NULL THEN 1 ELSE 0 END, t.query_id
-- render columnchart with (kind=stacked, title="{title}")"#;

/// The page's list: "Slowest queries" for the hours `{when}` says, ordered by the measure, which
/// comes first after the number (`{first}`). With the waits, which are in a view of their own,
/// `{waits}` is [`PAGE_LIST_WAITS`] and `{waits join}` joins it.
pub(super) const PAGE_LIST: &str = r#"WITH s AS (
    SELECT COALESCE(v.parent_query_id, p.query_id) AS query_id, SUM(rs.count_executions) AS runs, SUM(rs.avg_duration * rs.count_executions) / 1000 AS total_ms,
           SUM(rs.avg_cpu_time * rs.count_executions) / 1000 AS cpu_ms, SUM(rs.avg_logical_io_reads * rs.count_executions) AS pages,
           SUM(CASE WHEN rs.replica_group_id > 1 THEN rs.avg_duration * rs.count_executions ELSE 0 END) / 1000 AS secondaries_ms,
           MAX(rs.max_duration) / 1000.0 AS max_ms, COUNT(DISTINCT p.plan_id) AS plans,
           SUM(CASE WHEN rs.execution_type = 3 THEN rs.count_executions ELSE 0 END) AS timeouts, MAX(rs.last_execution_time) AS last_run
    FROM {db}.sys.query_store_runtime_stats AS rs
    JOIN {db}.sys.query_store_runtime_stats_interval AS i ON i.runtime_stats_interval_id = rs.runtime_stats_interval_id
    JOIN {db}.sys.query_store_plan AS p ON p.plan_id = rs.plan_id
    LEFT JOIN (SELECT DISTINCT query_variant_query_id, parent_query_id FROM {db}.sys.query_store_query_variant) AS v ON v.query_variant_query_id = p.query_id
    WHERE {when}
    GROUP BY COALESCE(v.parent_query_id, p.query_id)
){waits}
SELECT TOP (50) s.query_id, {first},
       CAST(s.max_ms AS decimal(18, 1)) AS max_ms, s.plans, s.timeouts, s.last_run,
       CAST(100 * s.secondaries_ms / NULLIF(s.total_ms, 0) AS decimal(5, 1)) AS percent_on_secondaries,
       CASE WHEN q.object_id <> 0 THEN COALESCE(OBJECT_SCHEMA_NAME(q.object_id, DB_ID({name})) + '.' + OBJECT_NAME(q.object_id, DB_ID({name})),
                                                'object ' + CAST(q.object_id AS varchar(20))) END AS module,
       t.query_sql_text
FROM s{waits join}
JOIN {db}.sys.query_store_query AS q ON q.query_id = s.query_id
JOIN {db}.sys.query_store_query_text AS t ON t.query_text_id = q.query_text_id
WHERE q.is_internal_query = 0 AND t.query_sql_text NOT LIKE '%sys.%query[_]store[_]%'
ORDER BY {order} DESC"#;

/// What each query of the page's list waited for in the same hours, all threads together,
/// without the threads of a parallel plan waiting for each other. As a float: the view's
/// milliseconds are whole, and their average per run would be cut to whole ones.
pub(super) const PAGE_LIST_WAITS: &str = r#", w AS (
    SELECT COALESCE(v.parent_query_id, p.query_id) AS query_id, CAST(SUM(ws.total_query_wait_time_ms) AS float) AS wait_ms
    FROM {db}.sys.query_store_wait_stats AS ws
    JOIN {db}.sys.query_store_runtime_stats_interval AS i ON i.runtime_stats_interval_id = ws.runtime_stats_interval_id
    JOIN {db}.sys.query_store_plan AS p ON p.plan_id = ws.plan_id
    LEFT JOIN (SELECT DISTINCT query_variant_query_id, parent_query_id FROM {db}.sys.query_store_query_variant) AS v ON v.query_variant_query_id = p.query_id
    WHERE {when} AND ws.wait_category_desc <> 'Parallelism'
    GROUP BY COALESCE(v.parent_query_id, p.query_id)
)"#;

/// The page's history of one query: the measure's average per run over the range, a line per
/// plan, and per replica group where replicas are told apart.
pub(super) const PAGE_HISTORY: &str = r#"SELECT i.start_time, 'plan ' + CAST(p.plan_id AS varchar(20))
       + CASE rs.replica_group_id WHEN 1 THEN '' ELSE ', ' + {replica rs} END
       AS plan_name, {amount} / SUM(rs.count_executions) AS {y}
FROM {db}.sys.query_store_runtime_stats AS rs
JOIN {db}.sys.query_store_runtime_stats_interval AS i ON i.runtime_stats_interval_id = rs.runtime_stats_interval_id
JOIN {db}.sys.query_store_plan AS p ON p.plan_id = rs.plan_id
WHERE i.end_time > {since}
  AND p.query_id IN (
      SELECT query_variant_query_id FROM {db}.sys.query_store_query_variant WHERE parent_query_id = {query} UNION ALL
      SELECT {query})
GROUP BY i.start_time, p.plan_id
       , rs.replica_group_id
ORDER BY i.start_time
-- render timechart with (title="{title}")"#;

/// The page's history of one query by what it waited for: the waits of its plans interval by
/// interval, against the runs of the same plan and interval.
pub(super) const PAGE_HISTORY_WAITS: &str = r#"WITH r AS (
    SELECT rs.runtime_stats_interval_id, rs.plan_id, SUM(rs.count_executions) AS runs
    FROM {db}.sys.query_store_runtime_stats AS rs
    JOIN {db}.sys.query_store_plan AS p ON p.plan_id = rs.plan_id
    WHERE p.query_id IN (
          SELECT query_variant_query_id FROM {db}.sys.query_store_query_variant WHERE parent_query_id = {query} UNION ALL
          SELECT {query})
    GROUP BY rs.runtime_stats_interval_id, rs.plan_id
), w AS (
    SELECT ws.runtime_stats_interval_id, ws.plan_id, CAST(SUM(ws.total_query_wait_time_ms) AS float) AS wait_ms
    FROM {db}.sys.query_store_wait_stats AS ws
    WHERE ws.plan_id IN (SELECT plan_id FROM r) AND ws.wait_category_desc <> 'Parallelism'
    GROUP BY ws.runtime_stats_interval_id, ws.plan_id
)
SELECT i.start_time, 'plan ' + CAST(r.plan_id AS varchar(20)) AS plan_name, SUM(COALESCE(w.wait_ms, 0)) / SUM(r.runs) AS avg_wait_ms
FROM r
JOIN {db}.sys.query_store_runtime_stats_interval AS i ON i.runtime_stats_interval_id = r.runtime_stats_interval_id
LEFT JOIN w ON w.runtime_stats_interval_id = r.runtime_stats_interval_id AND w.plan_id = r.plan_id
WHERE i.end_time > {since}
GROUP BY i.start_time, r.plan_id
ORDER BY i.start_time
-- render timechart with (title="Average waiting by plan, all threads together, ms")"#;

/// The page's plans of one query: what each did in the hours `{when}` says (`h.asked` is 1 for an
/// interval in them, else 0) beside what it did ever, and per replica group where replicas are
/// told apart. The numbers are added up by the plan's number, and its XML joined to the sums, as
/// grouping by it would compare whole plans. `{sums}` and `{max}` are the measure's own, and
/// `{took}` how long a run took where the measure is another; with the
/// waits, which are in a view of their own, `{waits}` is [`PAGE_PLANS_WAITS`] and `{waits join}`
/// [`PAGE_PLANS_WAITS_JOIN`].
pub(super) const PAGE_PLANS: &str = r#"WITH h AS (
    SELECT i.runtime_stats_interval_id, CASE WHEN {when} THEN 1 ELSE 0 END AS asked
    FROM {db}.sys.query_store_runtime_stats_interval AS i
), r AS (
    SELECT rs.plan_id,
           rs.replica_group_id,
           SUM(h.asked * rs.count_executions) AS runs, SUM(rs.count_executions) AS runs_ever,{sums}
           MIN(rs.first_execution_time) AS first_run, MAX(rs.last_execution_time) AS last_run
    FROM {db}.sys.query_store_runtime_stats AS rs
    JOIN h ON h.runtime_stats_interval_id = rs.runtime_stats_interval_id
    JOIN {db}.sys.query_store_plan AS p ON p.plan_id = rs.plan_id
    WHERE p.query_id IN (
          SELECT query_variant_query_id FROM {db}.sys.query_store_query_variant WHERE parent_query_id = {query} UNION ALL
          SELECT {query})
    GROUP BY rs.plan_id
             , rs.replica_group_id
){waits}
SELECT p.query_id, p.plan_id,
       {replica r} AS replica,
       r.runs, CAST({amount} / NULLIF(r.runs, 0) AS {average}) AS {y},{max} CAST({ever} / r.runs_ever AS {average}) AS avg_ever,{took}
       {forced} AS forced, p.is_parallel_plan AS parallel, r.first_run, r.last_run, p.query_plan
FROM r
JOIN {db}.sys.query_store_plan AS p ON p.plan_id = r.plan_id{waits join}
ORDER BY CASE WHEN r.runs > 0 THEN 0 ELSE 1 END, {y}, avg_ever, p.plan_id"#;

/// What each plan of [`PAGE_PLANS`] waited for in the same hours and ever, all threads together,
/// reckoned as in [`PAGE_HISTORY_WAITS`].
pub(super) const PAGE_PLANS_WAITS: &str = r#", w AS (
    SELECT ws.plan_id,
           ws.replica_group_id,
           CAST(SUM(h.asked * ws.total_query_wait_time_ms) AS float) AS wait_ms, CAST(SUM(ws.total_query_wait_time_ms) AS float) AS wait_ms_ever
    FROM {db}.sys.query_store_wait_stats AS ws
    JOIN h ON h.runtime_stats_interval_id = ws.runtime_stats_interval_id
    JOIN {db}.sys.query_store_plan AS p ON p.plan_id = ws.plan_id
    WHERE ws.wait_category_desc <> 'Parallelism'
      AND p.query_id IN (
          SELECT query_variant_query_id FROM {db}.sys.query_store_query_variant WHERE parent_query_id = {query} UNION ALL
          SELECT {query})
    GROUP BY ws.plan_id
             , ws.replica_group_id
)"#;

/// A plan that waited for nothing has no row in [`PAGE_PLANS_WAITS`].
pub(super) const PAGE_PLANS_WAITS_JOIN: &str = r#"
LEFT JOIN w ON w.plan_id = r.plan_id
           AND w.replica_group_id = r.replica_group_id"#;

/// Whether a row of [`PAGE_PLANS`] is forced for its replica group, as in [`PLANS_BY_REPLICA`].
pub(super) const PAGE_PLANS_FORCED_BY_REPLICA: &str = r#"CAST(CASE WHEN EXISTS (SELECT 1 FROM {db}.sys.query_store_plan_forcing_locations AS f WHERE f.plan_id = p.plan_id AND f.replica_group_id = r.replica_group_id)
                   OR (r.replica_group_id = 1 AND p.is_forced_plan = 1) THEN 1 ELSE 0 END AS bit)"#;

/// What one query waited for in the hours `{when}` says, by category, all threads together.
pub(super) const PAGE_WAITS: &str = r#"SELECT w.wait_category_desc AS wait, CAST(SUM(w.total_query_wait_time_ms) / 1000.0 AS decimal(18, 3)) AS seconds
FROM {db}.sys.query_store_wait_stats AS w
JOIN {db}.sys.query_store_runtime_stats_interval AS i ON i.runtime_stats_interval_id = w.runtime_stats_interval_id
JOIN {db}.sys.query_store_plan AS p ON p.plan_id = w.plan_id
WHERE {when}
  AND p.query_id IN (
      SELECT query_variant_query_id FROM {db}.sys.query_store_query_variant WHERE parent_query_id = {query} UNION ALL
      SELECT {query})
GROUP BY w.wait_category_desc
ORDER BY seconds DESC
-- render barchart with (title="What query {query} waited for, all threads together, seconds")"#;

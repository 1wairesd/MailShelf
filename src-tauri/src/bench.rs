//! Crate-internal operations benchmark (docs/migration.md §3).
//!
//! Runs the REAL data layer (migrations, DPAPI-equivalent crypto, FTS5,
//! repositories) headlessly against the same synthetic JSON that
//! `scripts/bench/electron-ops-bench.cjs` feeds to Electron's
//! `DatabaseService`, op for op. Results are written as JSON so
//! `scripts/bench/aggregate.mjs` can merge both sides.
//!
//! Invoked only through the ignored `bench_operations` test:
//!   $env:MAILSHELF_BENCH_JSON/.MAILSHELF_BENCH_DIR/MAILSHELF_BENCH_OUT/MAILSHELF_BENCH_RUN
//!   cargo test --release bench_operations -- --ignored --nocapture
//!
//! It never touches the production profile: the DB, master key and export
//! all live inside `MAILSHELF_BENCH_DIR`, which is wiped at startup.

#[cfg(test)]
mod ops {
    use std::fs;
    use std::path::PathBuf;
    use std::time::Instant;

    use serde::Serialize;

    use crate::commands::data::parse_import_file;
    use crate::crypto::CryptoStore;
    use crate::database;
    use crate::database::accounts::{AccountRepository, TagMode};
    use crate::database::groups::GroupsRepository;
    use crate::database::tag_rules::TagRulesRepository;
    use crate::models::{
        AccountFilters, AccountStatus, CreateGroupInput, CreateTagRuleInput, TagRuleFilterType,
        TagRuleTrigger,
    };

    #[derive(Serialize)]
    struct TimedOp {
        name: String,
        ms: f64,
        n: Option<u64>,
    }

    #[derive(Serialize)]
    struct BenchResult {
        app: &'static str,
        run: u32,
        crypto_init_ms: f64,
        crypto_init_result: &'static str,
        ops: Vec<TimedOp>,
        counts: Counts,
    }

    #[derive(Serialize)]
    struct Counts {
        imported: u32,
        search_hits: usize,
        fired_rules: usize,
    }

    fn ms(t: Instant) -> f64 {
        (t.elapsed().as_micros() as f64 / 1000.0 * 100.0).round() / 100.0
    }

    #[test]
    #[ignore = "operations benchmark; run via scripts/bench (needs MAILSHELF_BENCH_*)"]
    fn bench_operations() {
        let json_file =
            PathBuf::from(std::env::var("MAILSHELF_BENCH_JSON").expect("MAILSHELF_BENCH_JSON"));
        let data_dir =
            PathBuf::from(std::env::var("MAILSHELF_BENCH_DIR").expect("MAILSHELF_BENCH_DIR"));
        let out_file =
            PathBuf::from(std::env::var("MAILSHELF_BENCH_OUT").expect("MAILSHELF_BENCH_OUT"));
        let run = std::env::var("MAILSHELF_BENCH_RUN")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(0u32);

        // Fresh isolated profile every run — nothing from a previous run or the
        // real user profile may influence the measurement.
        fs::remove_dir_all(&data_dir).ok();
        fs::create_dir_all(&data_dir).unwrap();

        let mut ops: Vec<TimedOp> = Vec::new();

        // 1. key init (OS secret storage / DPAPI path)
        let t = Instant::now();
        let (crypto, crypto_result) = CryptoStore::init(&data_dir);
        let crypto_init_ms = ms(t);

        // 2. database open + migrations
        let mut timed = |name: &str, ms: f64, n: Option<u64>| {
            ops.push(TimedOp {
                name: name.to_string(),
                ms,
                n,
            })
        };
        let t = Instant::now();
        let mut conn = database::open(&data_dir.join("mailshelf.db")).unwrap();
        timed("db_open", ms(t), None);

        // 3. import (parse + validate, then single-transaction insert), same as data:import
        let t = Instant::now();
        let validated = parse_import_file(&json_file).unwrap();
        timed("import_parse_validate", ms(t), Some(validated.len() as u64));
        let n = validated.len() as u64;
        let t = Instant::now();
        let imported = AccountRepository::import(&mut conn, &crypto, &validated).unwrap();
        timed("import_accounts", ms(t), Some(n));

        // 4. account loading (bulk list, no filters)
        let t = Instant::now();
        let all = AccountRepository::get_all(&conn, &AccountFilters::default()).unwrap();
        timed("get_all_accounts", ms(t), Some(imported as u64));

        // 5. FTS5 search
        let filters = AccountFilters {
            search: Some("invoice refund".into()),
            ..Default::default()
        };
        let t = Instant::now();
        let found = AccountRepository::get_all(&conn, &filters).unwrap();
        timed("fts_search", ms(t), Some(imported as u64));

        // 6. JSON export (model build + decrypt + serialize + file write)
        let t = Instant::now();
        let exported = AccountRepository::export_all(&conn, &crypto).unwrap();
        let json = serde_json::to_string_pretty(
            &serde_json::json!({ "version": 1, "accounts": exported }),
        )
        .unwrap();
        fs::write(data_dir.join("bench-export.json"), json).unwrap();
        timed("export_json", ms(t), Some(imported as u64));

        // 7. bulk operations: add a tag to the first 1000 accounts, then status update
        let first1000: Vec<String> = all.iter().take(1000).map(|a| a.id.clone()).collect();
        let t = Instant::now();
        AccountRepository::bulk_update_tag(&mut conn, &first1000, "bench-tag", TagMode::Add)
            .unwrap();
        timed("bulk_update_tag_1000", ms(t), Some(first1000.len() as u64));
        let t = Instant::now();
        AccountRepository::bulk_update_status(&conn, &first1000, AccountStatus::Active).unwrap();
        timed(
            "bulk_update_status_1000",
            ms(t),
            Some(first1000.len() as u64),
        );

        // 8. groups: create 50, move 200 accounts into the first one
        let t = Instant::now();
        let group_ids: Vec<String> = (0..50)
            .map(|i| {
                GroupsRepository::create(
                    &conn,
                    &CreateGroupInput {
                        name: format!("group-{i:03}"),
                        color: None,
                        position: None,
                    },
                )
                .unwrap()
                .id
            })
            .collect();
        timed("create_groups_50", ms(t), Some(50));
        let t = Instant::now();
        GroupsRepository::add_accounts(&mut conn, &group_ids[0], &first1000[..200]).unwrap();
        timed("move_accounts_group_200", ms(t), Some(200));

        // 9. tag rules: create 20 (mixed filters), forced run over all accounts
        let t = Instant::now();
        for i in 0..20 {
            let by_tag = i % 3 == 0;
            TagRulesRepository::create(
                &conn,
                &CreateTagRuleInput {
                    filter_type: if by_tag {
                        TagRuleFilterType::Tag
                    } else {
                        TagRuleFilterType::All
                    },
                    tag: by_tag.then(|| format!("tag{i:02}")),
                    group_id: None,
                    from_status: AccountStatus::Active,
                    to_status: AccountStatus::WaitingReset,
                    trigger: TagRuleTrigger::AfterDays,
                    trigger_value: 1 + (i % 28),
                    enabled: Some(true),
                },
            )
            .unwrap();
        }
        timed("create_tag_rules_20", ms(t), Some(20));
        let t = Instant::now();
        let fired = TagRulesRepository::run_forced(&conn).unwrap();
        timed("tag_rules_run_forced", ms(t), Some(20));

        let result = BenchResult {
            app: "tauri",
            run,
            crypto_init_ms,
            crypto_init_result: crypto_result.as_str(),
            ops,
            counts: Counts {
                imported,
                search_hits: found.len(),
                fired_rules: fired.len(),
            },
        };
        fs::write(&out_file, serde_json::to_string_pretty(&result).unwrap()).unwrap();
        println!(
            "tauri ops bench run {run}: {} ops -> {}",
            result.ops.len(),
            out_file.display()
        );
    }
}

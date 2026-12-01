//! Regression fixtures for redacted, per-source diagnostic families and bounded output.

use super::*;
use std::fmt::Write;
use std::fs;

#[test]
fn mirrored_tick_spam_has_one_count_and_preserves_subsystem() {
    let mut lines = String::new();
    for n in 0..500 {
        writeln!(lines, "[01:02:03] [Worker-{n}/ERROR] [a.machine]: Error ticking reactor at ({n}, -{n}, 4) counter={n}").unwrap();
    }
    let mut acc = Accumulator::default();
    acc.scan("logs/latest.log".into(), &lines, false);
    acc.scan(".dmc/game_logs/run.log".into(), &lines, true);
    acc.scan(
        "crash.txt".into(),
        "[Worker-1/ERROR] [b.machine]: Error ticking reactor at (4, -4, 4) counter=4",
        false,
    );
    let output = acc.result();
    assert_eq!(output.groups.len(), 2);
    let repeated = &output.groups[0];
    assert_eq!(
        (repeated.count, repeated.first_line, repeated.last_line),
        (500, 1, 500)
    );
    assert_eq!(repeated.sources.len(), 2);
    assert!(repeated.sample.contains("a.machine"));
}

#[test]
fn mixin_target_phase_and_deepest_cause_identify_a_failure() {
    let trace = "[main/ERROR]: Mixin apply failed phase DEFAULT gear.mixins.json:Move -> game.Player\norg.spongepowered.asm.mixin.MixinApplyError: failed\nCaused by: gear.InjectException: missing field\n\tat gear.Hook.inject(Hook.java:53)";
    let mut acc = Accumulator::default();
    for (i, input) in [
        trace.into(),
        trace.into(),
        trace.replace("game.Player", "game.Mob"),
        trace.replace("missing field", "missing method"),
        trace.replace("DEFAULT", "PREINIT"),
    ]
    .iter()
    .enumerate()
    {
        acc.scan(format!("{i}.log"), input, false);
    }
    let output = acc.result();
    assert_eq!(output.groups.len(), 4);
    assert!(output
        .groups
        .iter()
        .all(|g| g.kind == "mixin" && g.count == 1 && g.last_line == 4));
    assert_eq!(
        output.groups.iter().map(|g| g.sources.len()).sum::<usize>(),
        5
    );
}

#[test]
fn exception_chain_ignores_framework_frames_but_retains_mod_callsite() {
    let trace = "java.lang.RuntimeException: boom\n\tat java.lang.Thread.run(Thread.java:12)\nCaused by: machine.FeedException: hopper\n\tat machine.Tick.run(Tick.java:41)";
    let mut acc = Accumulator::default();
    acc.scan(
        "trace".into(),
        &[
            trace.to_owned(),
            trace.replace("java:41", "java:50"),
            trace.replace("Tick.run", "Pipe.run"),
            trace.replace("FeedException", "DrainException"),
        ]
        .join("\n"),
        false,
    );
    let groups = acc.result().groups;
    assert_eq!(groups.len(), 3);
    assert_eq!(groups[0].count, 2);
    assert_eq!((groups[0].first_line, groups[0].last_line), (1, 8));
}

#[test]
fn omitted_count_is_distinct_and_deterministic() {
    let text = (0..300)
        .map(|n| format!("[main/ERROR] [mod{n}]: Error in pipe"))
        .collect::<Vec<_>>()
        .join("\n");
    let mut acc = Accumulator::default();
    acc.scan("latest".into(), &text, false);
    acc.scan("game".into(), &text, true);
    let result = acc.result();
    assert_eq!(result.groups.len(), GROUP_LIMIT);
    assert_eq!(result.omitted_group_count, 300 - GROUP_LIMIT);
    assert!(result.partial);
}

#[test]
fn shared_decoder_and_redactor_run_before_grouping() {
    let dir = tempfile::tempdir().unwrap();
    let logs = dir.path().join("logs");
    fs::create_dir(&logs).unwrap();
    let line = "[main/ERROR]: ticking machine with Bearer secret_123456\n";
    let bytes: Vec<_> = [0xfeff]
        .into_iter()
        .chain(line.encode_utf16())
        .flat_map(u16::to_le_bytes)
        .collect();
    fs::write(logs.join("latest.log"), bytes).unwrap();
    let output = diagnostic_groups(dir.path(), None, &Redactor::default()).unwrap();
    let sample = &output.groups[0].sample;
    assert!(sample.contains("<REDACTED:"));
    assert!(!sample.contains("secret_123456"));
}

#[test]
fn stable_tick_signature_and_sample_follow_the_largest_source() {
    let mut acc = Accumulator::default();
    let tick =
        "[01:02:03] [Worker-1/ERROR] [a.machine]: Error ticking reactor at (1, -1, 4) counter=1";
    acc.scan("short".into(), tick, false);
    let later = tick.replace('1', "2");
    let mixed = format!("[main/INFO] main menu ready\n{later}\n[main/ERROR] unrelated\n{tick}");
    acc.scan("long".into(), &mixed, true);
    let result = acc.result();
    assert_eq!(result.reached_milestone.as_deref(), Some("title_screen"));
    let group = &result.groups[0];
    assert_eq!(
        group.signature,
        "30cefbe2adbf5c8355fbbbe161fddb5c8811c5796d80e8f971179e5dac7d76be"
    );
    assert_eq!((group.count, group.first_line, group.last_line), (2, 2, 4));
    assert_eq!(group.sources, ["long", "short"]);
    assert_eq!(group.sample, later);
}

#[test]
#[ignore = "manual release timing fixture"]
fn bench_group_10000_tick_lines() {
    let mut lines = String::new();
    for n in 0..10_000 {
        writeln!(lines, "[01:02:03] [Worker-{n}/ERROR] [a.machine]: Error ticking reactor at ({n}, -{n}, 4) counter={n}").unwrap();
    }
    let run = || {
        let start = std::time::Instant::now();
        let mut acc = Accumulator::default();
        acc.scan("latest.log".into(), std::hint::black_box(&lines), true);
        let output = std::hint::black_box(acc.result());
        let elapsed = start.elapsed();
        assert_eq!(output.groups.len(), 1);
        assert_eq!(output.groups[0].count, 10_000);
        elapsed
    };
    run(); // Initialize lazy regexes before timing.
    let mut samples = std::array::from_fn::<_, 11, _>(|_| run());
    samples.sort_unstable();
    eprintln!("10,000-line tick grouping median: {:?}", samples[5]);
}

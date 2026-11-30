//! CLI driver for deterministic `malboot::elf` host fuzzing campaigns.

#![forbid(unsafe_code)]

use std::env;
use std::path::PathBuf;
use std::process::ExitCode;

use malrynth_elf_fuzz::{
    DEFAULT_SEED, FuzzOutcome, build_seed_corpus, dump_seed_corpus, load_or_init_corpus,
    run_campaign,
};

struct CliArgs {
    iterations: u64,
    seed: u64,
    corpus_dir: Option<PathBuf>,
    dump_corpus: Option<PathBuf>,
    json: bool,
}

fn parse_u64_hex_or_dec(raw: &str) -> Result<u64, String> {
    if let Some(hex) = raw.strip_prefix("0x").or_else(|| raw.strip_prefix("0X")) {
        u64::from_str_radix(hex, 16).map_err(|e| format!("invalid hex integer {raw:?}: {e}"))
    } else {
        raw.parse::<u64>()
            .map_err(|e| format!("invalid integer {raw:?}: {e}"))
    }
}

fn print_usage() {
    println!(
        "Usage: malrynth-elf-fuzz [--iterations N] [--seed HEX_OR_DEC] [--corpus-dir PATH] [--dump-corpus PATH] [--json]"
    );
}

fn parse_args() -> Result<Option<CliArgs>, String> {
    let mut iterations = 500_000u64;
    let mut seed = DEFAULT_SEED;
    let mut corpus_dir = None;
    let mut dump_corpus = None;
    let mut json = false;

    let mut it = env::args().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                print_usage();
                return Ok(None);
            }
            "--iterations" => {
                let val = it
                    .next()
                    .ok_or_else(|| "--iterations requires a value".to_string())?;
                iterations = parse_u64_hex_or_dec(&val)?;
            }
            "--seed" => {
                let val = it
                    .next()
                    .ok_or_else(|| "--seed requires a value".to_string())?;
                seed = parse_u64_hex_or_dec(&val)?;
            }
            "--corpus-dir" => {
                let val = it
                    .next()
                    .ok_or_else(|| "--corpus-dir requires a directory path".to_string())?;
                corpus_dir = Some(PathBuf::from(val));
            }
            "--dump-corpus" => {
                let val = it
                    .next()
                    .ok_or_else(|| "--dump-corpus requires a directory path".to_string())?;
                dump_corpus = Some(PathBuf::from(val));
            }
            "--json" => json = true,
            other => return Err(format!("unknown argument: {other}")),
        }
    }

    Ok(Some(CliArgs {
        iterations,
        seed,
        corpus_dir,
        dump_corpus,
        json,
    }))
}

fn main() -> ExitCode {
    let args = match parse_args() {
        Ok(Some(parsed)) => parsed,
        Ok(None) => return ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("error: {err}");
            print_usage();
            return ExitCode::from(2);
        }
    };

    if let Some(ref dump_dir) = args.dump_corpus
        && let Err(err) = dump_seed_corpus(dump_dir)
    {
        eprintln!(
            "error: failed to dump seed corpus to {}: {err}",
            dump_dir.display()
        );
        return ExitCode::FAILURE;
    }

    let corpus = match args.corpus_dir {
        Some(ref dir) => match load_or_init_corpus(dir) {
            Ok(loaded) => loaded,
            Err(err) => {
                eprintln!("error: failed to load corpus from {}: {err}", dir.display());
                return ExitCode::FAILURE;
            }
        },
        None => build_seed_corpus().into_iter().map(|s| s.bytes).collect(),
    };

    let stats = run_campaign(args.iterations, args.seed, &corpus);
    let secs = stats.elapsed.as_secs_f64();
    let exec_per_sec = if secs > 0.0 {
        (stats.iterations as f64) / secs
    } else {
        0.0
    };

    if args.json {
        print!(
            "{{\"seed\":\"{:#018x}\",\"iterations\":{},\"seed_corpus_count\":{},",
            stats.seed, stats.iterations, stats.seed_corpus_count
        );
        print!(
            "\"elapsed_seconds\":{:.6},\"exec_per_sec\":{:.1},\"crashes\":0,",
            secs, exec_per_sec
        );
        print!(
            "\"max_accepted_segments\":{},\"oversized_probes\":{},",
            stats.max_accepted_segments, stats.oversized_probes
        );
        print!(
            "\"full_span_mock_loads\":{},\"windowed_mock_loads\":{},\"outcomes\":{{",
            stats.full_span_mock_loads, stats.windowed_mock_loads
        );
        for (idx, outcome) in FuzzOutcome::ALL.iter().enumerate() {
            if idx > 0 {
                print!(",");
            }
            print!("\"{}\":{}", outcome.label(), stats.count(*outcome));
        }
        println!("}}}}");
    } else {
        println!("MALRYNTH ELF64 PARSER FUZZ CAMPAIGN");
        println!("  seed:                  {:#018x}", stats.seed);
        println!("  seed_corpus_count:     {}", stats.seed_corpus_count);
        println!("  iterations:            {}", stats.iterations);
        println!("  elapsed_seconds:       {:.4}", secs);
        println!("  throughput_exec_s:     {:.0}", exec_per_sec);
        println!("  crashes_or_panics:     0");
        println!("  max_accepted_segments: {}", stats.max_accepted_segments);
        println!("  oversized_probes:      {}", stats.oversized_probes);
        println!("  full_span_mock_loads:  {}", stats.full_span_mock_loads);
        println!("  windowed_mock_loads:   {}", stats.windowed_mock_loads);
        println!("  outcomes:");
        for outcome in FuzzOutcome::ALL {
            println!("    {:28} {}", outcome.label(), stats.count(outcome));
        }
    }

    ExitCode::SUCCESS
}

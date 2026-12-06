mod config;
mod control_panel;
mod dataset;
mod diagnostics;
mod pipeline;
mod netcdf_pipeline;
mod observation_pipeline;
mod river_channel;
mod river_series;
mod engine;
mod generator_cli;
mod grid_builder;
mod history;
mod source_bundle;
mod render;
mod time_finder;
mod view_state;

use anyhow::{Context, Result};
use config::Config;
use dataset::load_existing_sof;
use engine::SimulationEngine;
use std::io::{self, Write};

const DEFAULT_CONFIG: &str = "apps/simulator/config/simulator.json";

fn main() -> Result<()> {
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    if args.iter().any(|arg| arg == "--help" || arg == "-h") {
        print_help();
        return Ok(());
    }

    // Parse the command before looking for a config path. This prevents tokens
    // such as `get`, `generate`, and `diagnose` from being mistaken for JSON paths.
    let command = args.first().map(String::as_str).filter(|s| !s.starts_with('-'));
    match command {
        Some("get") => {
            let rest = &args[1..];
            let want_hycom = rest.iter().any(|arg| arg == "--hycom");
            let want_chlorophyll = rest.iter().any(|arg| arg == "--chlorophyll");
            let want_river_channels = rest.iter().any(|arg| arg == "--river-channels");
            if !want_hycom && !want_chlorophyll && !want_river_channels {
                anyhow::bail!("get では --hycom / --chlorophyll / --river-channels を指定してください。例: cargo run -p simulator -- get --hycom --chlorophyll --river-channels");
            }
            let config_arg = rest.iter().find(|arg| !arg.starts_with('-')).map(String::as_str).unwrap_or(DEFAULT_CONFIG);
            let force = rest.iter().any(|arg| arg == "--force");
            if want_hycom {
                get_hycom(config_arg, force)?;
            }
            if want_chlorophyll {
                get_chlorophyll(config_arg, force)?;
            }
            if want_river_channels {
                let offline = rest.iter().any(|arg| arg == "--offline");
                get_river_channels(config_arg, force, offline)?;
            }
            return Ok(());
        }
        Some("generate") => {
            let config_arg = args[1..].iter().find(|a| !a.starts_with('-')).map(String::as_str);
            return generator_cli::run(config_arg);
        }
        Some("diagnose") => return run_diagnose(&args[1..]),
        Some("simulate") | Some("simulation") => {
            let config_arg = args[1..].iter().find(|a| !a.starts_with('-')).map(String::as_str).unwrap_or(DEFAULT_CONFIG);
            return run_simulation(config_arg, &args[1..]);
        }
        Some(other) if other.ends_with(".json") || other.contains('/') => {
            // Backward compatibility: a config path as the first argument.
            return run_simulation(other, &args[1..]);
        }
        Some(other) => anyhow::bail!("不明なコマンド: {other}\n\n{HELP_TEXT}"),
        None => {}
    }

    let config_arg = args.iter().find(|arg| !arg.starts_with('-')).map(String::as_str).unwrap_or(DEFAULT_CONFIG);
    if args.iter().any(|arg| arg == "--y") {
        if confirm("すべての処理を Y で実行しますか？")? {
            return run_all(config_arg, true);
        }
        println!("N が選択されました。--y を指定しなかった場合と同じく、シミュレーションのみを実行します。\n");
        return run_simulation(config_arg, &args);
    }
    if args.iter().any(|arg| arg == "--all") {
        return run_all(config_arg, false);
    }
    if args.iter().any(|arg| arg == "--simulation") || args.is_empty() || args.iter().all(|a| a.starts_with('-')) {
        return run_simulation(config_arg, &args);
    }
    // A config path plus solver flags remains supported.
    run_simulation(config_arg, &args)
}

fn run_all(config_arg: &str, auto_yes: bool) -> Result<()> {
    println!("=== SOS 一括実行: get(if needed) → generate → diagnose → simulation ===\n");
    ensure_hycom_if_only_terrain_exists(config_arg)?;
    generator_cli::run_with_auto_yes(Some(config_arg), auto_yes)?;
    run_diagnose(&[config_arg.to_string()])?;
    run_simulation(config_arg, &[])?;
    println!("\n=== SOS 一括実行完了 ===");
    Ok(())
}

fn get_hycom(config_arg: &str, force: bool) -> Result<()> {
    let config = Config::load(config_arg)
        .with_context(|| format!("設定ファイルを読み込めません: {config_arg}"))?;
    println!("=== HYCOM 自動取得（Rust/curl） ===");
    println!("保存先: {}", config.input.netcdf.as_ref()
        .map(|nc| config.resolve(config.hycom_output_path(nc)).display().to_string())
        .unwrap_or_else(|| "input.netcdf 設定がありません".to_string()));
    netcdf_pipeline::download_hycom(&config, force)
}

/// 衛星クロロフィル観測の取得（HYCOM と同じく設定ファイル駆動・Rust/curl）。
fn get_chlorophyll(config_arg: &str, force: bool) -> Result<()> {
    let config = Config::load(config_arg)
        .with_context(|| format!("設定ファイルを読み込めません: {config_arg}"))?;
    println!("=== 衛星クロロフィル自動取得（Rust/curl・ERDDAP） ===");
    println!("保存先: {}", config.input.observations.chlorophyll.as_ref()
        .map(|chl| config.resolve(config.chlorophyll_output_path(chl)).display().to_string())
        .unwrap_or_else(|| "input.observations.chlorophyll 設定がありません".to_string()));
    observation_pipeline::download_chlorophyll(&config, force)
}

/// 実河道データ（OSM 中心線）の取得（表示専用・Overpass API）。
fn get_river_channels(config_arg: &str, force: bool, offline: bool) -> Result<()> {
    let config = Config::load(config_arg)
        .with_context(|| format!("設定ファイルを読み込めません: {config_arg}"))?;
    println!("=== 実河道自動取得（OpenStreetMap・Overpass API） ===");
    println!("保存先: {}", river_channel::channels_path(&config).display());
    river_channel::fetch_and_save(&config, force, offline)
}

/// In --all, if terrain is present but the configured ocean data is missing, fetch HYCOM.
fn ensure_hycom_if_only_terrain_exists(config_arg: &str) -> Result<()> {
    let config = Config::load(config_arg)
        .with_context(|| format!("設定ファイルを読み込めません: {config_arg}"))?;
    let Some(netcdf) = config.input.netcdf.as_ref() else { return Ok(()); };
    let Some(terrain_source) = config.input.terrain_source.as_ref().or(netcdf.terrain_file.as_ref()) else {
        return Ok(());
    };
    let terrain = config.resolve(terrain_source);
    let ocean = config.resolve(config.hycom_output_path(netcdf));
    if terrain.is_file() && !ocean.is_file() {
        println!("[AUTO] 地形データはありますが海洋入力がありません。HYCOMを自動取得します。\n");
        get_hycom(config_arg, false)?;
    }
    Ok(())
}

fn run_diagnose(args: &[String]) -> Result<()> {
    let json_value_index = args.iter().position(|a| a == "--json").map(|i| i + 1);
    let config_arg = args.iter().enumerate()
        .find(|(i, a)| !a.starts_with('-') && Some(*i) != json_value_index)
        .map(|(_, s)| s.as_str())
        .unwrap_or(DEFAULT_CONFIG);
    let config = Config::load(config_arg)
        .with_context(|| format!("設定ファイルを読み込めません: {config_arg}"))?;
    let resolved_config_path = if std::path::Path::new(config_arg).is_absolute() {
        std::path::PathBuf::from(config_arg)
    } else { std::env::current_dir()?.join(config_arg) };
    let preparation_error = netcdf_pipeline::prepare(&config, &resolved_config_path).err();
    let report = pipeline::diagnose_inputs(&config)?;
    if let Some(index) = args.iter().position(|a| a == "--json") {
        let out = args.get(index + 1)
            .ok_or_else(|| anyhow::anyhow!("--json の後に出力パスが必要です"))?;
        let report_path = config.resolve(out);
        diagnostics::write_json(&report, &report_path)?;
        println!("診断JSONを書き込みました: {}", report_path.display());
    }
    if let Some(error) = preparation_error {
        anyhow::bail!("NetCDF/GeoTIFF入力の前処理に失敗しました。diagnostics.json も確認してください: {error:#}");
    }
    anyhow::ensure!(!report.has_errors(), "元データ診断に ERROR があります。レポートを修正してから再実行してください。");
    Ok(())
}

fn run_simulation(config_path: &str, args: &[String]) -> Result<()> {
    let mut config = Config::load(config_path)
        .with_context(|| format!("設定ファイルを読み込めません: {config_path}"))?;
    if args.iter().any(|arg| arg == "--fresh") {
        config.output.resume_from_latest = false;
    }
    if args.iter().any(|arg| arg == "--resume") {
        config.output.resume_from_latest = true;
    }
    if args.iter().any(|arg| arg == "--cpu") {
        config.simulation.use_metal = false;
    }
    if args.iter().any(|arg| arg == "--metal") {
        config.simulation.use_metal = true;
    }

    println!("=== Suruga Ocean Simulator ===");
    println!("Mode: simulation only (existing SOF)");
    println!("Compute backend: {}", if config.simulation.use_metal { "Apple Metal" } else { "CPU reference" });
    println!("Config: {}", config.resolve(config_path).display());
    println!("Workspace: {}", config.workspace_root.display());
    println!("Resume latest checkpoint: {}", config.output.resume_from_latest);

    let bundle = load_existing_sof(&config)?;
    let render_enabled = config.render.enabled;
    let engine = SimulationEngine::new(config.clone(), bundle)?;
    if render_enabled {
        pollster::block_on(render::run(config, engine))?;
    } else {
        let mut engine = engine;
        engine.run_to_completion()?;
    }
    Ok(())
}

fn confirm(question: &str) -> Result<bool> {
    loop {
        print!("{} [y/N] ", question);
        io::stdout().flush()?;
        let mut line = String::new();
        if io::stdin().read_line(&mut line)? == 0 {
            return Ok(false);
        }
        match line.trim().to_ascii_lowercase().as_str() {
            "y" | "yes" => return Ok(true),
            "" | "n" | "no" => return Ok(false),
            _ => println!("Y または N で入力してください。"),
        }
    }
}

const HELP_TEXT: &str = "Suruga Ocean Simulator\n\nUsage:\n  cargo run -p simulator -- get --hycom [--chlorophyll] [--river-channels] [config.json] [--force]\n  cargo run -p simulator -- generate [config.json]\n  cargo run -p simulator -- diagnose [config.json] [--json report.json]\n  cargo run -p simulator -- simulate [config.json] [--fresh|--resume] [--cpu|--metal]\n  cargo run -p simulator -- --simulation [config.json] [--fresh|--resume] [--cpu|--metal]\n  cargo run -p simulator -- --all [config.json]\n  cargo run -p simulator -- --y [config.json]\n\nCommands:\n  get --hycom          Download the HYCOM subset for input.netcdf.region\n  get --chlorophyll    Download satellite chlorophyll for input.observations.chlorophyll\n  get --river-channels Download real river channel centerlines (OSM) for the land overlay\n  generate             Prepare NetCDF inputs and generate input.sof\n  diagnose             Validate inputs and write diagnostics.json\n  simulate             Run only from an existing input.sof\n  --all                Run get-if-needed, generate, diagnose, and simulation\n  --y                  Ask once; Y runs the full pipeline, N runs simulation only\n\nOptions:\n  --force       Re-download HYCOM/chlorophyll/river channels even if the target file exists\n  --offline     Reprocess river channels from the cached raw Overpass response (target/)\n  --fresh       Ignore checkpoints and start from SOF initial state\n  --resume      Resume from the latest valid checkpoint\n  --cpu         Use the CPU reference solver\n  --metal       Use Apple Metal compute";

fn print_help() { println!("{HELP_TEXT}"); }

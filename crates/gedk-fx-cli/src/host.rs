//! `gedk-fx host`: loads a built CLAP or VST3 plug-in headless and measures it.
//!
//! `measure` reports the figures a parity check compares with a REAPER baseline:
//! CPU time per block, reported latency, memory per instance, and, for a bundle
//! built with `--dev-telemetry`, panel frame time and panel memory. `render`
//! writes one frame of the plug-in panel to a PNG file. `describe` and `process`
//! render a plug-in offline for a check: `describe` lists its parameters, and
//! `process` runs phases of audio through it, read as JSON from stdin.

use std::fs::File;
use std::io::{BufWriter, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::time::{Duration, Instant};

use gedk_fx_host::{
    AudioPluginHandle, DevTelemetryReader, HostEvent, LoadedPlugin, PluginFormat, PluginOutEvent,
    telemetry::load_plugin_with_telemetry,
};

const HOST_USAGE: &str = "usage:
  gedk-fx host measure <bundle> [--format <clap|vst3>] [--sample-rate <hz>] [--block <frames>] [--seconds <s>] [--passes <n>] [--instances <n>] [--frames <n>] [--json]
      load a CLAP or VST3 bundle and measure CPU time per block, reported latency, memory per instance,
      and, for a bundle built with `gedk-fx plugin build --dev-telemetry`, panel frame time and panel memory.
      Each figure is the median of the passes. Defaults: 48000 Hz, 512 frames, 10 s, 5 passes, 8 instances, 60 panel frames.
  gedk-fx host render <bundle> --out <file.png> [--format <clap|vst3>] [--scale <factor>]
      write one panel frame of a bundle built with `--dev-telemetry` to a PNG file
  gedk-fx host describe <bundle> [--format <clap|vst3>]
      print the parameters and the reported latency of a bundle as JSON
  gedk-fx host process <bundle> [--format <clap|vst3>]
      read {\"phases\": [...]} from stdin, render each phase offline in a fresh instance, and print {\"results\": [...]}
      (see `gedk-fx host process --help`)";

const PROCESS_HELP: &str = "gedk-fx host process <bundle> [--format <clap|vst3>]

Reads one JSON object from stdin:
  {\"phases\": [{\"id\": \"<name>\", \"sampleRate\": 48000, \"blockSize\": 512,
                \"settings\": {\"values\": {\"<param id>\": <value>}},
                \"moves\": [{\"atFrame\": 1024, \"paramId\": \"<param id>\", \"value\": <value>}],
                \"midi\": [{\"frame\": 0, \"bytes\": [144, 60, 100]}],
                \"input\": [[<left samples>], [<right samples>]]}]}
Parameter ids and values are those `gedk-fx host describe` prints. Each phase runs in a fresh
instance, in blocks of `blockSize` frames, for the length of `input`.
Prints {\"results\": [{\"id\", \"channels\": [[...], [...]], \"blocks\", \"reportedLatency\", \"blockMsMax\"}]}.
NaN and the infinities print as the strings \"NaN\", \"Infinity\" and \"-Infinity\".";

/// Hidden subcommand: one memory pass in a fresh process, so each pass starts from a clean heap.
const MEMORY_PASS: &str = "__memory-pass";

pub fn run(args: &[String]) -> ExitCode {
    match args.first().map(String::as_str) {
        Some("measure") => run_measure(&args[1..]),
        Some("render") => run_render(&args[1..]),
        Some("describe") => run_offline(&args[1..], Offline::Describe),
        Some("process") => run_offline(&args[1..], Offline::Process),
        Some(MEMORY_PASS) => run_memory_pass(&args[1..]),
        Some("--help" | "-h") | None => {
            println!("{HOST_USAGE}");
            ExitCode::SUCCESS
        }
        Some(other) => usage_error(&format!("unknown host command `{other}`")),
    }
}

fn usage_error(message: &str) -> ExitCode {
    eprintln!("gedk-fx host: {message}\n{HOST_USAGE}");
    ExitCode::from(2)
}

#[derive(Debug, Clone)]
struct MeasureArgs {
    bundle: PathBuf,
    format: Option<PluginFormat>,
    sample_rate: f64,
    block: usize,
    seconds: f64,
    passes: usize,
    instances: usize,
    frames: usize,
    json: bool,
}

impl MeasureArgs {
    fn blocks_per_pass(&self) -> usize {
        ((self.sample_rate * self.seconds) / self.block as f64).ceil() as usize
    }

    fn to_args(&self) -> Vec<String> {
        let mut out = vec![
            self.bundle.display().to_string(),
            "--sample-rate".into(),
            self.sample_rate.to_string(),
            "--block".into(),
            self.block.to_string(),
            "--seconds".into(),
            self.seconds.to_string(),
            "--instances".into(),
            self.instances.to_string(),
            "--frames".into(),
            self.frames.to_string(),
        ];
        if let Some(format) = self.format {
            out.push("--format".into());
            out.push(format_name(format).into());
        }
        out
    }
}

fn format_name(format: PluginFormat) -> &'static str {
    match format {
        PluginFormat::Clap => "clap",
        PluginFormat::Vst3 => "vst3",
    }
}

fn parse_format(value: &str) -> Result<PluginFormat, String> {
    match value.trim().to_ascii_lowercase().as_str() {
        "clap" => Ok(PluginFormat::Clap),
        "vst3" => Ok(PluginFormat::Vst3),
        other => Err(format!(
            "unknown `--format` `{other}` (expected `clap` or `vst3`)"
        )),
    }
}

fn parse_number<T: std::str::FromStr>(flag: &str, value: Option<&String>) -> Result<T, String> {
    let value = value.ok_or_else(|| format!("`{flag}` needs a value"))?;
    value
        .parse()
        .map_err(|_| format!("`{flag}` needs a number, got `{value}`"))
}

fn parse_measure_args(args: &[String]) -> Result<Option<MeasureArgs>, String> {
    if args.iter().any(|a| a == "--help" || a == "-h") {
        return Ok(None);
    }
    let mut parsed = MeasureArgs {
        bundle: PathBuf::new(),
        format: None,
        sample_rate: 48_000.0,
        block: 512,
        seconds: 10.0,
        passes: 5,
        instances: 8,
        frames: 60,
        json: false,
    };
    let mut bundle = None;
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--format" => {
                parsed.format = Some(parse_format(
                    it.next().ok_or("`--format` needs `clap` or `vst3`")?,
                )?)
            }
            "--sample-rate" => parsed.sample_rate = parse_number(arg, it.next())?,
            "--block" => parsed.block = parse_number(arg, it.next())?,
            "--seconds" => parsed.seconds = parse_number(arg, it.next())?,
            "--passes" => parsed.passes = parse_number(arg, it.next())?,
            "--instances" => parsed.instances = parse_number(arg, it.next())?,
            "--frames" => parsed.frames = parse_number(arg, it.next())?,
            "--json" => parsed.json = true,
            flag if flag.starts_with('-') => return Err(format!("unknown option `{flag}`")),
            path if bundle.is_none() => bundle = Some(PathBuf::from(path)),
            extra => return Err(format!("unexpected argument `{extra}`")),
        }
    }
    parsed.bundle = bundle.ok_or("expected a CLAP or VST3 bundle")?;
    if parsed.sample_rate <= 0.0 || !parsed.sample_rate.is_finite() {
        return Err("`--sample-rate` must be above 0".into());
    }
    if parsed.block == 0 {
        return Err("`--block` must be above 0".into());
    }
    if parsed.seconds <= 0.0 || !parsed.seconds.is_finite() {
        return Err("`--seconds` must be above 0".into());
    }
    if parsed.passes == 0 || parsed.instances == 0 {
        return Err("`--passes` and `--instances` must be above 0".into());
    }
    Ok(Some(parsed))
}

/// Deterministic white noise at half scale on every channel.
struct Signal {
    inputs: Vec<Vec<f32>>,
    outputs: Vec<Vec<f32>>,
}

impl Signal {
    fn new(inputs: usize, outputs: usize, block: usize) -> Self {
        let mut state: u32 = 0x9E37_79B9;
        let mut noise = || {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            (state as f32 / u32::MAX as f32 - 0.5) as f32
        };
        Self {
            inputs: (0..inputs)
                .map(|_| (0..block).map(|_| noise()).collect())
                .collect(),
            outputs: vec![vec![0.0; block]; outputs],
        }
    }

    fn process(
        &mut self,
        handle: &mut AudioPluginHandle,
        block: usize,
        out_events: &mut [PluginOutEvent],
    ) -> Result<(), String> {
        let inputs: Vec<&[f32]> = self.inputs.iter().map(Vec::as_slice).collect();
        let mut outputs: Vec<&mut [f32]> = self.outputs.iter_mut().map(Vec::as_mut_slice).collect();
        let no_events: &[HostEvent] = &[];
        handle
            .process_block(&inputs, &mut outputs, block, no_events, out_events)
            .map(|_| ())
            .map_err(|e| format!("process failed: {e}"))
    }
}

struct Instance {
    plugin: LoadedPlugin,
    handle: AudioPluginHandle,
    signal: Signal,
    telemetry: Option<DevTelemetryReader>,
}

fn load_instance(
    bundle: &Path,
    format: Option<PluginFormat>,
    sample_rate: f64,
    block: usize,
) -> Result<Instance, String> {
    let (mut plugin, _) = load_plugin_with_telemetry(bundle, format)
        .map_err(|e| format!("cannot load {}: {e}", bundle.display()))?;
    plugin
        .activate(sample_rate, block)
        .map_err(|e| format!("cannot activate {}: {e}", bundle.display()))?;
    let handle = plugin
        .make_audio_handle()
        .map_err(|e| format!("cannot start audio for {}: {e}", bundle.display()))?;
    // The dev telemetry ABI binds to the newest instance, which exists once the plug-in is active.
    let telemetry = DevTelemetryReader::probe(&plugin);
    let signal = Signal::new(handle.num_inputs(), handle.num_outputs(), block);
    Ok(Instance {
        plugin,
        handle,
        signal,
        telemetry,
    })
}

fn median(values: &mut [f64]) -> f64 {
    values.sort_by(f64::total_cmp);
    let mid = values.len() / 2;
    if values.len() % 2 == 0 {
        (values[mid - 1] + values[mid]) / 2.0
    } else {
        values[mid]
    }
}

#[derive(Debug, Default)]
struct MemoryPass {
    per_instance: f64,
    panel: Option<f64>,
}

fn run_measure(args: &[String]) -> ExitCode {
    let parsed = match parse_measure_args(args) {
        Ok(Some(p)) => p,
        Ok(None) => {
            println!("{HOST_USAGE}");
            return ExitCode::SUCCESS;
        }
        Err(e) => return usage_error(&e),
    };
    match measure(&parsed) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("gedk-fx host measure: {e}");
            ExitCode::FAILURE
        }
    }
}

fn measure(args: &MeasureArgs) -> Result<(), String> {
    let mut out_events = vec![PluginOutEvent::default(); 256];
    let mut instance = load_instance(&args.bundle, args.format, args.sample_rate, args.block)?;
    let blocks = args.blocks_per_pass();

    let mut cpu = Vec::with_capacity(args.passes);
    for _ in 0..args.passes {
        instance.plugin.reset();
        let mut busy = Duration::ZERO;
        for _ in 0..blocks {
            let start = Instant::now();
            instance
                .signal
                .process(&mut instance.handle, args.block, &mut out_events)?;
            busy += start.elapsed();
        }
        cpu.push(busy.as_secs_f64() * 1e6 / blocks as f64);
    }
    let latency = instance.plugin.latency_samples();

    let mut frame_times = Vec::new();
    if let Some(telemetry) = &instance.telemetry {
        let mut pixels = Vec::new();
        // The first frame sizes the buffer, so each timed call renders once.
        if telemetry.render_rgba_into(1.0, &mut pixels).is_some() {
            for _ in 0..args.passes {
                let start = Instant::now();
                for _ in 0..args.frames {
                    telemetry
                        .render_rgba_into(1.0, &mut pixels)
                        .ok_or("the panel rendered no frame")?;
                }
                frame_times.push(start.elapsed().as_secs_f64() * 1e3 / args.frames as f64);
            }
        }
    }
    let descriptor = instance.plugin.descriptor().clone();
    drop(instance);

    let exe = std::env::current_exe().map_err(|e| format!("cannot find the gedk-fx binary: {e}"))?;
    let mut memory = Vec::with_capacity(args.passes);
    let mut panel_memory = Vec::new();
    for _ in 0..args.passes {
        let pass = run_memory_child(&exe, args)?;
        memory.push(pass.per_instance);
        if let Some(panel) = pass.panel {
            panel_memory.push(panel);
        }
    }

    let cpu_us = median(&mut cpu);
    let memory_bytes = median(&mut memory);
    let frame_ms = (!frame_times.is_empty()).then(|| median(&mut frame_times));
    let panel_bytes = (!panel_memory.is_empty()).then(|| median(&mut panel_memory));

    if args.json {
        let value = serde_json::json!({
            "bundle": args.bundle.display().to_string(),
            "plugin": descriptor.name,
            "format": format_name(descriptor.format),
            "sample_rate": args.sample_rate,
            "block": args.block,
            "seconds": args.seconds,
            "passes": args.passes,
            "instances": args.instances,
            "cpu_time_per_block_us": cpu_us,
            "latency_samples": latency,
            "memory_per_instance_bytes": memory_bytes,
            "panel_frame_time_ms": frame_ms,
            "panel_memory_bytes": panel_bytes,
        });
        println!("{value:#}");
    } else {
        println!(
            "{} [{}] at {} Hz, block {}, median of {} passes of {} s",
            descriptor.name,
            format_name(descriptor.format),
            args.sample_rate,
            args.block,
            args.passes,
            args.seconds
        );
        println!("CPU time per block   {cpu_us:.2} µs");
        println!("reported latency     {latency} samples");
        println!(
            "memory per instance  {} ({} instances)",
            bytes(memory_bytes),
            args.instances
        );
        match (frame_ms, panel_bytes) {
            (Some(ms), Some(panel)) => {
                println!("panel frame time     {ms:.3} ms ({} frames)", args.frames);
                println!("panel memory         {}", bytes(panel));
            }
            _ => println!(
                "panel                not measured: build the bundle with `gedk-fx plugin build --dev-telemetry`"
            ),
        }
    }
    Ok(())
}

fn bytes(value: f64) -> String {
    if value.abs() >= 1024.0 * 1024.0 {
        format!("{:.2} MB", value / (1024.0 * 1024.0))
    } else {
        format!("{:.1} KB", value / 1024.0)
    }
}

fn run_memory_child(exe: &Path, args: &MeasureArgs) -> Result<MemoryPass, String> {
    let output = Command::new(exe)
        .arg("host")
        .arg(MEMORY_PASS)
        .args(args.to_args())
        .output()
        .map_err(|e| format!("cannot start the memory pass: {e}"))?;
    if !output.status.success() {
        return Err(format!(
            "the memory pass failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let mut pass = MemoryPass::default();
    for line in text.lines() {
        if let Some(v) = line.strip_prefix("per_instance=") {
            pass.per_instance = v.trim().parse().map_err(|_| "bad memory pass output")?;
        } else if let Some(v) = line.strip_prefix("panel=") {
            pass.panel = Some(v.trim().parse().map_err(|_| "bad memory pass output")?);
        }
    }
    Ok(pass)
}

/// One memory pass: the process memory with N instances, minus the process memory with none,
/// divided by N. Each instance processes the full pass of audio first. The panel figure is the
/// growth of the process memory while one instance renders its panel frames.
fn run_memory_pass(args: &[String]) -> ExitCode {
    let parsed = match parse_measure_args(args) {
        Ok(Some(p)) => p,
        Ok(None) => return ExitCode::SUCCESS,
        Err(e) => return usage_error(&e),
    };
    match memory_pass(&parsed) {
        Ok(pass) => {
            println!("per_instance={}", pass.per_instance);
            if let Some(panel) = pass.panel {
                println!("panel={panel}");
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

fn memory_pass(args: &MeasureArgs) -> Result<MemoryPass, String> {
    let mut out_events = vec![PluginOutEvent::default(); 256];
    let before = resident_bytes().ok_or("this platform reports no process memory")?;
    let mut instances = Vec::with_capacity(args.instances);
    for _ in 0..args.instances {
        let mut instance = load_instance(&args.bundle, args.format, args.sample_rate, args.block)?;
        for _ in 0..args.blocks_per_pass() {
            instance
                .signal
                .process(&mut instance.handle, args.block, &mut out_events)?;
        }
        instances.push(instance);
    }
    let after = resident_bytes().ok_or("this platform reports no process memory")?;
    let per_instance = (after as f64 - before as f64) / args.instances as f64;

    let panel = match instances.last().and_then(|i| i.telemetry.as_ref()) {
        Some(telemetry) => {
            let start = resident_bytes().ok_or("this platform reports no process memory")?;
            let mut pixels = Vec::new();
            let mut rendered = false;
            for _ in 0..args.frames {
                if telemetry.render_rgba_into(1.0, &mut pixels).is_none() {
                    rendered = false;
                    break;
                }
                rendered = true;
            }
            if rendered {
                let end = resident_bytes().ok_or("this platform reports no process memory")?;
                Some(end as f64 - start as f64)
            } else {
                None
            }
        }
        None => None,
    };
    drop(instances);
    Ok(MemoryPass {
        per_instance,
        panel,
    })
}

fn run_render(args: &[String]) -> ExitCode {
    if args.iter().any(|a| a == "--help" || a == "-h") {
        println!("{HOST_USAGE}");
        return ExitCode::SUCCESS;
    }
    let mut bundle = None;
    let mut out = None;
    let mut format = None;
    let mut scale = 1.0f64;
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        let result: Result<(), String> = match arg.as_str() {
            "--out" => it
                .next()
                .map(|v| out = Some(PathBuf::from(v)))
                .ok_or_else(|| "`--out` needs a file".into()),
            "--format" => it
                .next()
                .ok_or_else(|| "`--format` needs `clap` or `vst3`".to_string())
                .and_then(|v| parse_format(v))
                .map(|f| format = Some(f)),
            "--scale" => parse_number(arg, it.next()).map(|v| scale = v),
            flag if flag.starts_with('-') => Err(format!("unknown option `{flag}`")),
            path if bundle.is_none() => {
                bundle = Some(PathBuf::from(path));
                Ok(())
            }
            extra => Err(format!("unexpected argument `{extra}`")),
        };
        if let Err(e) = result {
            return usage_error(&e);
        }
    }
    let (Some(bundle), Some(out)) = (bundle, out) else {
        return usage_error("expected a bundle and `--out <file.png>`");
    };
    match render(&bundle, format, scale, &out) {
        Ok((w, h)) => {
            println!("wrote {} ({w}x{h})", out.display());
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("gedk-fx host render: {e}");
            ExitCode::FAILURE
        }
    }
}

fn render(
    bundle: &Path,
    format: Option<PluginFormat>,
    scale: f64,
    out: &Path,
) -> Result<(u32, u32), String> {
    let instance = load_instance(bundle, format, 48_000.0, 512)?;
    let telemetry = instance.telemetry.as_ref().ok_or(
        "the bundle exports no panel frames: build it with `gedk-fx plugin build --dev-telemetry`",
    )?;
    let frame = telemetry
        .render_rgba(scale)
        .ok_or("the panel rendered no frame")?;
    let file = File::create(out).map_err(|e| format!("cannot write {}: {e}", out.display()))?;
    let mut encoder = png::Encoder::new(BufWriter::new(file), frame.width, frame.height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder
        .write_header()
        .and_then(|mut w| w.write_image_data(&frame.pixels))
        .map_err(|e| format!("cannot encode {}: {e}", out.display()))?;
    Ok((frame.width, frame.height))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Offline {
    Describe,
    Process,
}

fn run_offline(args: &[String], op: Offline) -> ExitCode {
    if args.iter().any(|a| a == "--help" || a == "-h") {
        println!(
            "{}",
            if op == Offline::Process {
                PROCESS_HELP
            } else {
                HOST_USAGE
            }
        );
        return ExitCode::SUCCESS;
    }
    let mut bundle = None;
    let mut format = None;
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        let result = match arg.as_str() {
            "--format" => it
                .next()
                .ok_or_else(|| "`--format` needs `clap` or `vst3`".to_string())
                .and_then(|v| parse_format(v))
                .map(|f| format = Some(f)),
            flag if flag.starts_with('-') => Err(format!("unknown option `{flag}`")),
            path if bundle.is_none() => {
                bundle = Some(PathBuf::from(path));
                Ok(())
            }
            extra => Err(format!("unexpected argument `{extra}`")),
        };
        if let Err(e) = result {
            return usage_error(&e);
        }
    }
    let Some(bundle) = bundle else {
        return usage_error("expected a CLAP or VST3 bundle");
    };
    let result = match op {
        Offline::Describe => describe(&bundle, format),
        Offline::Process => {
            let mut input = String::new();
            std::io::stdin()
                .read_to_string(&mut input)
                .map_err(|e| format!("cannot read stdin: {e}"))
                .and_then(|_| process(&bundle, format, &input))
        }
    };
    match result {
        Ok(value) => {
            println!("{value}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!(
                "gedk-fx host {}: {e}",
                if op == Offline::Process {
                    "process"
                } else {
                    "describe"
                }
            );
            ExitCode::FAILURE
        }
    }
}

fn load_plain(bundle: &Path, format: Option<PluginFormat>) -> Result<LoadedPlugin, String> {
    match format {
        Some(f) => LoadedPlugin::load_with_format(bundle, f),
        None => LoadedPlugin::load(bundle),
    }
    .map_err(|e| format!("cannot load {}: {e}", bundle.display()))
}

fn describe(bundle: &Path, format: Option<PluginFormat>) -> Result<serde_json::Value, String> {
    let mut plugin = load_plain(bundle, format)?;
    plugin
        .activate(48_000.0, 512)
        .map_err(|e| format!("cannot activate {}: {e}", bundle.display()))?;
    let parameters: Vec<_> = plugin
        .parameters()
        .iter()
        .filter(|p| !p.is_hidden && !p.is_read_only)
        .map(|p| {
            serde_json::json!({
                "id": p.id.to_string(),
                "name": p.name,
                "min": p.min_value,
                "max": p.max_value,
                "default": p.default_value,
                "stepped": p.is_stepped,
                "bypass": p.is_bypass,
            })
        })
        .collect();
    let descriptor = plugin.descriptor();
    Ok(serde_json::json!({
        "plugin": descriptor.name,
        "format": format_name(descriptor.format),
        "inputs": plugin.main_input_channels(),
        "outputs": plugin.main_output_channels(),
        "reportedLatency": plugin.latency_samples(),
        "parameters": parameters,
    }))
}

#[derive(serde::Deserialize)]
struct ProcessRequest {
    phases: Vec<Phase>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct Phase {
    id: String,
    sample_rate: f64,
    block_size: usize,
    #[serde(default)]
    settings: Settings,
    #[serde(default)]
    moves: Vec<Move>,
    #[serde(default)]
    midi: Vec<MidiEvent>,
    input: Vec<Vec<f32>>,
}

#[derive(serde::Deserialize, Default)]
struct Settings {
    #[serde(default)]
    values: std::collections::BTreeMap<String, f64>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct Move {
    at_frame: usize,
    param_id: String,
    value: f64,
}

#[derive(serde::Deserialize)]
struct MidiEvent {
    frame: usize,
    bytes: Vec<u8>,
}

fn param_id(text: &str) -> Result<u32, String> {
    text.parse()
        .map_err(|_| format!("parameter id `{text}` is not one `gedk-fx host describe` prints"))
}

fn sample_json(value: f32) -> serde_json::Value {
    if value.is_finite() {
        serde_json::json!(value)
    } else if value.is_nan() {
        serde_json::json!("NaN")
    } else if value > 0.0 {
        serde_json::json!("Infinity")
    } else {
        serde_json::json!("-Infinity")
    }
}

fn process(
    bundle: &Path,
    format: Option<PluginFormat>,
    input: &str,
) -> Result<serde_json::Value, String> {
    let request: ProcessRequest =
        serde_json::from_str(input).map_err(|e| format!("bad request on stdin: {e}"))?;
    // One instance stays loaded for the whole run, so the library stays mapped while
    // each phase loads and drops its own fresh instance.
    let _keep_loaded = load_plain(bundle, format)?;
    let mut results = Vec::with_capacity(request.phases.len());
    for phase in &request.phases {
        results.push(
            process_phase(bundle, format, phase)
                .map_err(|e| format!("phase `{}`: {e}", phase.id))?,
        );
    }
    Ok(serde_json::json!({ "results": results }))
}

fn process_phase(
    bundle: &Path,
    format: Option<PluginFormat>,
    phase: &Phase,
) -> Result<serde_json::Value, String> {
    if phase.block_size == 0 || !(phase.sample_rate > 0.0) {
        return Err("`sampleRate` and `blockSize` must be above 0".into());
    }
    let frames = phase.input.first().map_or(0, Vec::len);
    if phase.input.iter().any(|c| c.len() != frames) {
        return Err("every input channel needs the same length".into());
    }
    let mut plugin = load_plain(bundle, format)?;
    plugin
        .activate(phase.sample_rate, phase.block_size)
        .map_err(|e| format!("cannot activate: {e}"))?;
    let mut handle = plugin
        .make_audio_handle()
        .map_err(|e| format!("cannot start audio: {e}"))?;

    let mut events: Vec<(usize, HostEvent)> = Vec::new();
    for (id, value) in &phase.settings.values {
        let param_id = param_id(id)?;
        events.push((
            0,
            HostEvent::ParamValue {
                param_id,
                value: *value,
                sample_offset: 0,
            },
        ));
    }
    for m in &phase.moves {
        let param_id = param_id(&m.param_id)?;
        events.push((
            m.at_frame,
            HostEvent::ParamValue {
                param_id,
                value: m.value,
                sample_offset: 0,
            },
        ));
    }
    for m in &phase.midi {
        let mut data = [0u8; 3];
        for (slot, byte) in data.iter_mut().zip(&m.bytes) {
            *slot = *byte;
        }
        events.push((
            m.frame,
            HostEvent::MidiRaw {
                data,
                sample_offset: 0,
            },
        ));
    }
    events.sort_by_key(|(frame, _)| *frame);

    let ins = handle.num_inputs();
    let outs = handle.num_outputs();
    let mut out_channels = vec![Vec::with_capacity(frames); 2];
    let mut in_block = vec![vec![0.0f32; phase.block_size]; ins];
    let mut out_block = vec![vec![0.0f32; phase.block_size]; outs];
    let mut out_events = vec![PluginOutEvent::default(); 256];
    let mut block_events = Vec::new();
    let mut next_event = 0;
    let mut blocks = 0usize;
    let mut block_ms_max = 0.0f64;
    let mut start = 0;
    while start < frames {
        let len = phase.block_size.min(frames - start);
        for (c, buf) in in_block.iter_mut().enumerate() {
            // A plug-in with more inputs than the phase reuses its channels in turn.
            let source = &phase.input[c % phase.input.len().max(1)];
            buf[..len].copy_from_slice(&source[start..start + len]);
        }
        block_events.clear();
        while next_event < events.len() && events[next_event].0 < start + len {
            let offset = (events[next_event].0.max(start) - start) as u32;
            block_events.push(with_offset(events[next_event].1, offset));
            next_event += 1;
        }
        let inputs: Vec<&[f32]> = in_block.iter().map(|b| &b[..len]).collect();
        let mut outputs: Vec<&mut [f32]> = out_block.iter_mut().map(|b| &mut b[..len]).collect();
        let began = Instant::now();
        handle
            .process_block(&inputs, &mut outputs, len, &block_events, &mut out_events)
            .map_err(|e| format!("process failed: {e}"))?;
        block_ms_max = block_ms_max.max(began.elapsed().as_secs_f64() * 1e3);
        blocks += 1;
        for (c, channel) in out_channels.iter_mut().enumerate() {
            // A mono plug-in feeds both channels.
            match out_block.get(c).or_else(|| out_block.first()) {
                Some(buf) => channel.extend_from_slice(&buf[..len]),
                None => channel.extend(std::iter::repeat_n(0.0, len)),
            }
        }
        start += len;
    }
    let channels: Vec<Vec<serde_json::Value>> = out_channels
        .iter()
        .map(|c| c.iter().copied().map(sample_json).collect())
        .collect();
    Ok(serde_json::json!({
        "id": phase.id,
        "channels": channels,
        "blocks": blocks,
        "reportedLatency": plugin.latency_samples(),
        "blockMsMax": block_ms_max,
    }))
}

fn with_offset(event: HostEvent, offset: u32) -> HostEvent {
    match event {
        HostEvent::ParamValue {
            param_id, value, ..
        } => HostEvent::ParamValue {
            param_id,
            value,
            sample_offset: offset,
        },
        HostEvent::MidiRaw { data, .. } => HostEvent::MidiRaw {
            data,
            sample_offset: offset,
        },
        other => other,
    }
}

/// The resident memory of this process in bytes.
#[cfg(target_os = "linux")]
fn resident_bytes() -> Option<u64> {
    let statm = std::fs::read_to_string("/proc/self/statm").ok()?;
    let pages: u64 = statm.split_whitespace().nth(1)?.parse().ok()?;
    // SAFETY: sysconf has no preconditions.
    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    (page > 0).then(|| pages * page as u64)
}

/// The resident memory of this process in bytes.
#[cfg(target_os = "macos")]
#[allow(deprecated)]
fn resident_bytes() -> Option<u64> {
    let mut info: libc::mach_task_basic_info = unsafe { std::mem::zeroed() };
    let mut count = libc::MACH_TASK_BASIC_INFO_COUNT;
    // SAFETY: `info` is a valid out buffer of `count` natural-sized words.
    let status = unsafe {
        libc::task_info(
            libc::mach_task_self(),
            libc::MACH_TASK_BASIC_INFO,
            &mut info as *mut _ as libc::task_info_t,
            &mut count,
        )
    };
    (status == libc::KERN_SUCCESS).then_some(info.resident_size)
}

/// The working set of this process in bytes.
#[cfg(windows)]
fn resident_bytes() -> Option<u64> {
    use windows_sys::Win32::System::ProcessStatus::{
        GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut counters: PROCESS_MEMORY_COUNTERS = unsafe { std::mem::zeroed() };
    counters.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
    // SAFETY: `counters` is a valid out buffer whose size is in `cb`.
    let ok = unsafe { GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, counters.cb) };
    (ok != 0).then_some(counters.WorkingSetSize as u64)
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn resident_bytes() -> Option<u64> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn measure_defaults_match_the_parity_protocol() {
        let parsed = parse_measure_args(&args(&["fx.clap"])).unwrap().unwrap();
        assert_eq!(parsed.sample_rate, 48_000.0);
        assert_eq!(parsed.block, 512);
        assert_eq!(parsed.seconds, 10.0);
        assert_eq!(parsed.passes, 5);
        assert_eq!(parsed.instances, 8);
        assert_eq!(parsed.blocks_per_pass(), 938);
    }

    #[test]
    fn memory_pass_arguments_round_trip() {
        let parsed = parse_measure_args(&args(&[
            "fx.vst3",
            "--format",
            "vst3",
            "--block",
            "64",
            "--seconds",
            "1",
        ]))
        .unwrap()
        .unwrap();
        let again = parse_measure_args(&parsed.to_args()).unwrap().unwrap();
        assert_eq!(again.bundle, parsed.bundle);
        assert_eq!(again.format, Some(PluginFormat::Vst3));
        assert_eq!(again.block, 64);
        assert_eq!(again.seconds, 1.0);
    }

    #[test]
    fn measure_rejects_bad_options() {
        assert!(parse_measure_args(&args(&[])).is_err());
        assert!(parse_measure_args(&args(&["fx.clap", "--block", "0"])).is_err());
        assert!(parse_measure_args(&args(&["fx.clap", "--format", "au"])).is_err());
        assert!(parse_measure_args(&args(&["fx.clap", "--bogus"])).is_err());
    }

    #[test]
    fn median_takes_the_middle_value() {
        assert_eq!(median(&mut [3.0, 1.0, 2.0]), 2.0);
        assert_eq!(median(&mut [4.0, 1.0, 2.0, 3.0]), 2.5);
    }

    #[test]
    fn this_process_reports_its_memory() {
        if cfg!(any(target_os = "linux", target_os = "macos", windows)) {
            assert!(resident_bytes().unwrap() > 0);
        }
    }
}

mod measure;
mod network;
mod signals;
use h3_audio::{
    compile_layout, Extractor, Mode, Output, Route, Speaker, Stereo, DEFAULT_GAIN, RATE,
};
use std::{env, error::Error, fs::File, io::BufWriter, path::Path};

type Result<T> = std::result::Result<T, Box<dyn Error>>;
type Writer = hound::WavWriter<BufWriter<File>>;
const HELP: &str = "h3-lab bench REPORT.json [BLOCKS]
h3-lab demo OUTPUT.wav [adaptive|ms|off]
h3-lab render INPUT.wav OUTPUT.wav [adaptive|ms|off]
h3-lab master BIND SECONDS PEER KEYFILE [PEER KEYFILE ...]
h3-lab node BIND SECONDS MASTER KEYFILE OUT.wav

Use stereo 48000 Hz audio and a separate 32-byte binary key file per peer.";

fn mode(s: Option<&String>) -> Result<Mode> {
    match s.map(String::as_str).unwrap_or("adaptive") {
        "adaptive" => Ok(Mode::Adaptive),
        "ms" => Ok(Mode::MidSide),
        "off" => Ok(Mode::Off),
        _ => Err(HELP.into()),
    }
}
fn writer(path: &str) -> Result<Writer> {
    Ok(hound::WavWriter::create(
        path,
        hound::WavSpec {
            channels: 2,
            sample_rate: RATE as u32,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        },
    )?)
}
fn write_frame(w: &mut Writer, v: Stereo) -> Result<()> {
    for x in v {
        w.write_sample((h3_audio::limit(x) * 32767.) as i16)?;
    }
    Ok(())
}
struct Rear {
    engine: Extractor,
    outputs: [Output; 2],
}
impl Rear {
    fn new() -> Self {
        let mut routes = [Route::default(); 2];
        compile_layout(&Speaker::rear_pair(), &mut routes).unwrap();
        Self {
            engine: Extractor::new(),
            outputs: routes.map(Output::new),
        }
    }
    fn frame(&mut self, frame: Stereo, mode: Mode) -> Stereo {
        let scene = self.engine.frame(frame, mode, 0.65);
        std::array::from_fn(|c| self.outputs[c].frame(&scene, DEFAULT_GAIN, &mut []))
    }
}
fn render(input: &str, output: &str, mode: Mode) -> Result<()> {
    let mut r = hound::WavReader::open(input)?;
    let spec = r.spec();
    if spec.channels != 2 || spec.sample_rate != RATE as u32 {
        return Err("expected stereo 48000 Hz WAV".into());
    }
    if Path::new(output).exists() && std::fs::canonicalize(input)? == std::fs::canonicalize(output)?
    {
        return Err("input and output must differ".into());
    }
    let mut out = writer(output)?;
    let mut rear = Rear::new();
    let mut samples: Box<dyn Iterator<Item = hound::Result<f32>> + '_> = match spec.sample_format {
        hound::SampleFormat::Float => Box::new(r.samples::<f32>()),
        hound::SampleFormat::Int => {
            let scale = 2.0_f32.powi(spec.bits_per_sample as i32 - 1);
            Box::new(r.samples::<i32>().map(move |x| x.map(|s| s as f32 / scale)))
        }
    };
    while let Some(l) = samples.next() {
        let right = samples.next().ok_or("incomplete stereo frame")??;
        write_frame(&mut out, rear.frame([l?, right], mode))?;
    }
    out.finalize()?;
    Ok(())
}
fn run(a: &[String]) -> Result<()> {
    match a.first().map(String::as_str) {
        Some("bench") if (2..=3).contains(&a.len()) => {
            let blocks = a.get(2).map(|s| s.parse()).transpose()?.unwrap_or(2000);
            if !(1000..=1_000_000).contains(&blocks) {
                return Err("benchmark blocks must be 1000..1000000".into());
            }
            measure::run(&a[1], blocks)
        }
        Some("demo") if (2..=3).contains(&a.len()) => {
            let mut w = writer(&a[1])?;
            let mut rear = Rear::new();
            let m = mode(a.get(2))?;
            let mut source = signals::Source::new();
            for _ in 0..RATE * 3 {
                write_frame(&mut w, rear.frame(source.next(), m))?;
            }
            w.finalize()?;
            Ok(())
        }
        Some("render") if (3..=4).contains(&a.len()) => render(&a[1], &a[2], mode(a.get(3))?),
        Some("master") | Some("node") => network::run(a),
        Some("--help") | Some("-h") => {
            println!("{HELP}");
            Ok(())
        }
        _ => Err(HELP.into()),
    }
}
fn main() {
    if let Err(e) = run(&env::args().skip(1).collect::<Vec<_>>()) {
        eprintln!("{e}");
        std::process::exit(1);
    }
}

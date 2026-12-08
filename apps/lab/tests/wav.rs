use std::{fs, path::Path, process::Command};

fn run(args: &[&str]) -> bool {
    Command::new(env!("CARGO_BIN_EXE_h3-lab"))
        .args(args)
        .status()
        .unwrap()
        .success()
}

#[test]
fn wav_entry_points_render_integer_float_and_muted_audio() {
    let dir = std::env::temp_dir().join(format!("h3-wav-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let demo = dir.join("demo.wav");
    let off = dir.join("off.wav");
    let float = dir.join("float.wav");
    let name = |p: &Path| p.to_str().unwrap().to_owned();
    assert!(run(&["demo", &name(&demo), "adaptive"]));
    let mut reader = hound::WavReader::open(&demo).unwrap();
    assert_eq!(reader.duration(), 144000);
    assert!(reader.samples::<i16>().any(|s| s.unwrap() != 0));
    drop(reader);
    assert!(run(&["render", &name(&demo), &name(&off), "off"]));
    assert!(hound::WavReader::open(&off)
        .unwrap()
        .samples::<i16>()
        .all(|x| x.unwrap() == 0));
    let spec = hound::WavSpec {
        channels: 2,
        sample_rate: 48000,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let mut writer = hound::WavWriter::create(&float, spec).unwrap();
    for i in 0..2400 {
        let x = (i as f32 * 0.1).sin() * 0.5;
        writer.write_sample(x).unwrap();
        writer.write_sample(-x).unwrap();
    }
    writer.finalize().unwrap();
    assert!(run(&["render", &name(&float), &name(&off), "ms"]));
    let mut reader = hound::WavReader::open(&off).unwrap();
    assert_eq!(reader.duration(), 2400);
    assert!(reader.samples::<i16>().any(|s| s.unwrap() != 0));
    drop(reader);
    assert!(!run(&["render", &name(&demo), &name(&demo)]));
    assert_eq!(hound::WavReader::open(&demo).unwrap().duration(), 144000);
    fs::remove_dir_all(dir).unwrap();
}

//! Check meeting devices and CPU CAM++ voiceprint loading without recording audio.
#[path = "../src/audio.rs"]
#[allow(dead_code)]
mod audio;
#[path = "../src/download.rs"]
#[allow(dead_code)]
mod download;
#[path = "../src/speaker.rs"]
#[allow(dead_code)]
mod speaker;

fn main() -> anyhow::Result<()> {
    for source in [audio::AudioSource::System, audio::AudioSource::Microphone] {
        let devices = audio::devices(source)?;
        println!("{}: {} devices", source.label(), devices.len());
    }
    let Some(path) = std::env::args_os().nth(1) else {
        println!(
            "Pass a 3dspeaker_speech_campplus_sv_zh_en_16k-common_advanced.onnx path to check CPU inference."
        );
        return Ok(());
    };
    let mut model = speaker::SpeakerAttributor::new(std::path::Path::new(&path))?;
    // Synthetic signal only: exercise the model contract, not speaker accuracy.
    let samples: Vec<f32> = (0..32_000)
        .map(|i| {
            let time = i as f32 / 16_000.;
            0.1 * (time * 220. * std::f32::consts::TAU).sin()
        })
        .collect();
    let _ = model.assign(&samples)?;
    println!("sherpa-onnx CAM++ CPU model input/output contract: OK (synthetic audio)");
    Ok(())
}

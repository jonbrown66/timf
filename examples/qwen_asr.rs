//! Spike: Qwen3-ASR through llama.cpp mtmd.
//!
//! Usage: cargo run --example qwen_asr -- <model.gguf> <mmproj.gguf> <wav>

use std::ffi::CString;
use std::num::NonZeroU32;
use std::pin::pin;

use anyhow::{Context as _, Result, bail};
use llama_cpp_2::context::params::LlamaContextParams;
use llama_cpp_2::llama_backend::LlamaBackend;
use llama_cpp_2::llama_batch::LlamaBatch;
use llama_cpp_2::model::params::LlamaModelParams;
use llama_cpp_2::model::{LlamaChatMessage, LlamaModel};
use llama_cpp_2::mtmd::{
    MtmdBitmap, MtmdContext, MtmdContextParams, MtmdInputText, mtmd_default_marker,
};
use llama_cpp_2::sampling::LlamaSampler;

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let model_path = args
        .next()
        .context("usage: qwen_asr <model.gguf> <mmproj.gguf> <wav>")?;
    let mmproj_path = args.next().context("missing mmproj")?;
    let wav_path = args.next().context("missing wav")?;

    let wave = sherpa_onnx::Wave::read(&wav_path).context("read wav")?;
    anyhow::ensure!(wave.sample_rate() == 16000, "wav must be 16 kHz mono");

    let backend = LlamaBackend::init()?;
    let model_params = pin!(LlamaModelParams::default().with_n_gpu_layers(0));
    let model = LlamaModel::load_from_file(&backend, &model_path, &model_params)?;
    let marker = mtmd_default_marker();
    let mtmd_params = MtmdContextParams {
        use_gpu: false,
        print_timings: true,
        n_threads: 4,
        media_marker: CString::new(marker)?,
        image_min_tokens: -1,
        image_max_tokens: -1,
    };
    let mut mtmd = MtmdContext::init_from_file(&mmproj_path, &model, &mtmd_params)?;
    anyhow::ensure!(mtmd.support_audio(), "model does not support audio");

    let template = model.chat_template(None)?;
    let messages = [LlamaChatMessage::new(
        "user".to_owned(),
        format!("{marker}Transcribe"),
    )?];
    let prompt = model.apply_chat_template(&template, &messages, true)?;
    eprintln!("prompt: {prompt}");

    let bitmap = MtmdBitmap::from_audio_data(wave.samples())?;
    let chunks = mtmd.tokenize(
        MtmdInputText {
            text: prompt,
            add_special: true,
            parse_special: true,
        },
        &[&bitmap],
    )?;

    let ctx_params = LlamaContextParams::default()
        .with_n_ctx(NonZeroU32::new(4096))
        .with_n_batch(512)
        .with_n_threads(4)
        .with_n_threads_batch(4);
    let mut ctx = model.new_context(&backend, ctx_params)?;
    let n_past = chunks.eval_chunks(&mut mtmd, &mut ctx, 0, 0, 512, true)?;
    if n_past <= 0 {
        bail!("mtmd eval produced no positions");
    }

    let mut sampler = LlamaSampler::greedy();
    let mut batch = LlamaBatch::new(1, 1);
    let mut output = Vec::new();
    for pos in (n_past..).take(256) {
        let token = sampler.sample(&ctx, -1);
        sampler.accept(token);
        if model.vocab().is_eog(token) {
            break;
        }
        output.push(token);
        batch.clear();
        batch.add(token, pos, &[0], true)?;
        ctx.decode(&mut batch)?;
    }
    let bytes = model.vocab().detokenize(&output, true, false);
    let text = String::from_utf8_lossy(&bytes);
    println!("OUT: {text}");
    Ok(())
}

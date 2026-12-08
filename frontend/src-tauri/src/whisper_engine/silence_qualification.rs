//! Opt-in replay through both production decoders. Fixtures can remain private and outside git.

use super::*;

#[derive(Deserialize)]
struct ReplayCase {
    name: String,
    wav: PathBuf,
    /// Empty means silence; otherwise every substring must survive recognition.
    #[serde(default)]
    expected_contains: Vec<String>,
    #[serde(default = "unity_gain")]
    gain: f32,
    prompt: Option<String>,
}

fn unity_gain() -> f32 {
    1.0
}

#[test]
fn vocabulary_prefix_fits_the_native_prompt_budget() {
    for (input_len, text_context, expected_len) in [
        (223, 448, 223),
        (224, 448, 223),
        (300, 448, 223),
        (224, 256, 127),
        (300, 1024, 224),
        (10, 0, 0),
    ] {
        let mut tokens: Vec<WhisperTokenId> = (0..input_len).collect();
        WhisperEngine::truncate_initial_prompt_tokens(&mut tokens, text_context);
        assert_eq!(tokens, (0..expected_len).collect::<Vec<_>>());
    }
}

#[tokio::test]
async fn silence_gate_preserves_the_model_required_error() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let engine = WhisperEngine::new_with_models_dir(Some(temp.path().to_path_buf()))?;
    for samples in [Vec::new(), vec![0.0; 480], vec![1e-5; 480]] {
        let error = engine
            .transcribe_audio_with_confidence(samples.clone(), Some("no".into()), None)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("No model loaded"));
        let error = engine
            .transcribe_audio(samples, Some("no".into()), None)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("No model loaded"));
    }
    Ok(())
}

/// MEETILY_WHISPER_CASES is a JSON array of {name, wav, expected_contains?, gain?, prompt?}.
/// WAVs must be 16 kHz (PCM16 or float32). Float32 preserves near-silence below PCM16's floor.
/// GPU is opt-in so a CPU run also works without access to a display/GPU session.
#[tokio::test]
#[ignore = "requires MEETILY_WHISPER_MODEL and MEETILY_WHISPER_CASES; optional MEETILY_WHISPER_GPU=1"]
async fn real_model_silence_and_speech_replay() -> Result<()> {
    let model = std::env::var("MEETILY_WHISPER_MODEL")?;
    let cases_path = std::env::var("MEETILY_WHISPER_CASES")?;
    let cases: Vec<ReplayCase> = serde_json::from_slice(&std::fs::read(cases_path)?)?;
    anyhow::ensure!(!cases.is_empty(), "replay manifest must contain cases");
    anyhow::ensure!(
        cases.iter().any(|case| case.expected_contains.is_empty())
            && cases.iter().any(|case| !case.expected_contains.is_empty()),
        "qualification requires both silence and speech expectations"
    );

    let use_gpu = std::env::var("MEETILY_WHISPER_GPU").as_deref() == Ok("1");
    let hardware = crate::audio::HardwareProfile::detect();
    let acceleration = whisper_context_acceleration_for(
        WhisperCompiledBackend::current(),
        hardware.gpu_type,
        hardware.performance_tier,
    );
    anyhow::ensure!(
        !use_gpu || acceleration.use_gpu,
        "GPU backend was not compiled in"
    );
    let context = WhisperContext::new_with_params(
        &model,
        WhisperContextParameters {
            use_gpu,
            flash_attn: use_gpu && acceleration.flash_attn,
            gpu_device: acceleration.gpu_device,
            ..Default::default()
        },
    )?;
    let temp = tempfile::tempdir()?;
    let engine = WhisperEngine::new_with_models_dir(Some(temp.path().to_path_buf()))?;
    // Inject only the requested model into this test engine; native preferences and recordings
    // are never changed. All recognition parameters and text extraction stay in production code.
    *engine.current_context.write().await = Some(context);
    println!(
        "Whisper replay: backend={}, gpu={use_gpu}, flash_attn={}, strict_silence={}",
        acceleration.compiled_backend.as_str(),
        use_gpu && acceleration.flash_attn,
        super::super::labs::strict_silence_enabled()
    );

    let mut failures = Vec::new();
    for case in cases {
        let (mut samples, sample_rate) = crate::diarization::dsp::read_wav(&case.wav)?;
        anyhow::ensure!(sample_rate == 16_000, "{} must be 16 kHz", case.name);
        anyhow::ensure!(!samples.is_empty(), "{} is empty", case.name);
        anyhow::ensure!(
            case.gain.is_finite() && case.gain > 0.0,
            "invalid replay gain"
        );
        for sample in &mut samples {
            *sample *= case.gain;
        }
        anyhow::ensure!(
            samples.iter().all(|sample| sample.is_finite()),
            "nonfinite audio"
        );

        let (with_confidence, confidence, is_partial) = engine
            .transcribe_audio_with_confidence(
                samples.clone(),
                Some("no".into()),
                case.prompt.as_deref(),
            )
            .await?;
        anyhow::ensure!(
            is_partial == (samples.len() < 240_000),
            "partial flag changed"
        );
        if case.expected_contains.is_empty() && with_confidence.is_empty() {
            anyhow::ensure!(confidence == 0.0, "silence confidence must be zero");
        }
        let plain = engine
            .transcribe_audio(samples, Some("no".into()), case.prompt.as_deref())
            .await?;
        for (path, text) in [("with_confidence", with_confidence), ("plain", plain)] {
            let lower = text.to_lowercase();
            let passed = if case.expected_contains.is_empty() {
                text.trim().is_empty()
            } else {
                case.expected_contains
                    .iter()
                    .all(|part| lower.contains(&part.to_lowercase()))
            };
            // Case labels identify failures without copying private speech into our test output.
            // Debug builds of the native library may still log tokens; keep replay logs local.
            println!(
                "{} {path}: {}",
                case.name,
                if passed { "PASS" } else { "FAIL" }
            );
            if !passed {
                failures.push(format!("{} ({path})", case.name));
            }
        }
    }
    anyhow::ensure!(
        failures.is_empty(),
        "replay failed: {}",
        failures.join(", ")
    );
    Ok(())
}

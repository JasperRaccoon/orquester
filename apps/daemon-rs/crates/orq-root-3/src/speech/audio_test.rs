use super::*;

/// streaming skips silence but restores the onset and includes a short last frame exactly once
#[test]
fn streaming_restores_the_onset() {
    let config = SpeechAudioConfig { frame_samples: 512, filter_silence: true, native_streaming: true, long_form: false, max_audio_ms: 0 };
    let mut audio = create_speech_audio(config);
    audio.append(vec![0.0; 512 * 32]);
    audio.score(0, &[0.0; 32]).unwrap();
    assert!(audio.take(false).is_empty());
    audio.append(vec![1.0; 512]);
    audio.score(32, &[0.8]).unwrap();
    assert!(audio.take(false).is_empty());
    audio.append(vec![2.0; 512]);
    audio.score(33, &[0.9]).unwrap();
    let speech = audio.take(false).swap_remove(0);
    assert!(speech.len() > 1024);
    assert_eq!(speech[speech.len() - 1024..], [[1.0; 512], [2.0; 512]].concat());
    audio.append(vec![3.0; 7]);
    audio.score(34, &[0.4]).unwrap();
    assert_eq!(audio.take(true), [[3.0; 7]]);
}

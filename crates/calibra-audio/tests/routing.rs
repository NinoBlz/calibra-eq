use calibra_audio::{Generator, MAX_LEVEL_DB, extract_channel, level_to_gain};

#[test]
fn noise_goes_only_to_the_chosen_output_and_fades_in() {
    let mut g = Generator::new(48_000, 1, level_to_gain(-12.0));
    let mut buf = vec![9.0f32; 48_000 * 4 * 3];
    let sent = g.fill(&mut buf, 4);
    assert_eq!(sent.len(), 48_000 * 3);
    assert!(
        buf.chunks(4)
            .all(|f| f[0] == 0.0 && f[2] == 0.0 && f[3] == 0.0)
    );
    assert!(buf.chunks(4).zip(&sent).all(|(f, s)| f[1] == *s));
    let rms = |x: &[f32]| (x.iter().map(|v| v * v).sum::<f32>() / x.len() as f32).sqrt();
    assert!(rms(&sent[..4_800]) < 0.2 * rms(&sent[96_000..]));
}

#[test]
fn level_is_capped_for_safety() {
    assert_eq!(MAX_LEVEL_DB, -6.0);
    assert_eq!(level_to_gain(20.0), level_to_gain(-6.0));
}

#[test]
fn takes_one_channel_out_of_interleaved_frames() {
    assert_eq!(
        extract_channel(&[1.0, 2.0, 3.0, 4.0], 2, 1).collect::<Vec<_>>(),
        [2.0, 4.0]
    );
}

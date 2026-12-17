use super::*;

#[test]
fn only_playback_descriptors_select_the_card() {
    assert_eq!(playback_index("/dev/snd/pcmC12D0p"), Some(12));
    for path in [
        "/dev/snd/pcmC2D0c",
        "/dev/snd/controlC0",
        "/dev/snd/pcmC0Dp",
        "pcmC2D0p",
    ] {
        assert_eq!(playback_index(path), None);
    }
}

#[test]
fn usb_pcm_excludes_capture_and_checks_both_channels() {
    let s = "Front Left: Playback 44 [30%] [-20.16dB] [on]\nFront Right: Playback 44 [30%] [-20.16dB] [on]\nMono: Capture 140 [95%] [on]";
    let l = alsa_level(s).unwrap();
    assert_eq!(l.channels, [30, 30]);
    assert!(l.verify(Action::Volume { value: 30 }).is_ok());
    assert!(l.verify(Action::Mute).is_err());
    assert!(alsa_level(&s.replace("[on]", "[off]"))
        .unwrap()
        .verify(Action::Mute)
        .is_ok());
    assert!(alsa_level(&s.replacen("30%", "60%", 1))
        .unwrap()
        .verify(Action::Volume { value: 30 })
        .is_err());
    assert!(alsa_level("Mono: Capture 44 [30%] [on]").is_none());
    assert!(alsa_level("Mono: Playback 0 [0%]")
        .unwrap()
        .verify(Action::Volume { value: 1 })
        .is_err());
}

#[test]
fn desktop_levels() {
    assert!(wp_level("Volume: 0.60 [MUTED]")
        .unwrap()
        .verify(Action::Mute)
        .is_ok());
    assert!(wp_level("Volume: NaN").is_none());
    assert_eq!(
        percentages(
            "Volume: front-left: 39322 / 60% / -13.3 dB, front-right: 39322 / 60% / -13.3 dB"
        ),
        [60, 60]
    );
}

#[test]
fn commands_are_fixed_and_bounded() {
    let usb = Output::Alsa {
        card: Some("UACDemoV10".into()),
        control: "PCM",
    };
    for (output, expected) in [
        (Output::PipeWire, vec!["set-volume", WP, "60%"]),
        (Output::Pulse, vec!["set-sink-volume", PA, "60%"]),
        (
            usb,
            vec!["-c", "UACDemoV10", "sset", "PCM", "playback", "60%"],
        ),
    ] {
        let c = output.command(Action::Volume { value: 60 }).unwrap();
        assert!(c.get_args().eq(expected));
        assert!(output.command(Action::Volume { value: 81 }).is_err());
        for (op, switch, digit) in [(Action::Mute, "mute", "1"), (Action::Unmute, "unmute", "0")] {
            let c = output.command(op).unwrap();
            assert_eq!(
                c.get_args().last().unwrap(),
                if matches!(output, Output::Alsa { .. }) {
                    switch
                } else {
                    digit
                }
            );
        }
    }
}

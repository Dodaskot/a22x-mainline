// SPDX-License-Identifier: GPL-2.0-or-later
//! The fixture holds invented values. The expected sums are those of the
//! blocks that the phone's own parameter library built from the same invented
//! files, run on a PC (see tests/speech/README.md).
use crate::controls::Local;
use crate::protocol::*;
use crate::speech::*;
use crate::tests::Tree;
use std::path::Path;

const FILES: [(&str, &str); 13] = [
    (
        "AudioParamOptions.xml",
        include_str!("../tests/speech/AudioParamOptions.xml"),
    ),
    (
        "Speech_AudioParam.xml",
        include_str!("../tests/speech/Speech_AudioParam.xml"),
    ),
    (
        "Speech_ParamUnitDesc.xml",
        include_str!("../tests/speech/Speech_ParamUnitDesc.xml"),
    ),
    (
        "SpeechGeneral_AudioParam.xml",
        include_str!("../tests/speech/SpeechGeneral_AudioParam.xml"),
    ),
    (
        "SpeechDMNR_AudioParam.xml",
        include_str!("../tests/speech/SpeechDMNR_AudioParam.xml"),
    ),
    (
        "SpeechDMNR_ParamUnitDesc.xml",
        include_str!("../tests/speech/SpeechDMNR_ParamUnitDesc.xml"),
    ),
    (
        "SpeechMagiClarity_AudioParam.xml",
        include_str!("../tests/speech/SpeechMagiClarity_AudioParam.xml"),
    ),
    (
        "SpeechNetwork_AudioParam.xml",
        include_str!("../tests/speech/SpeechNetwork_AudioParam.xml"),
    ),
    (
        "SpeechNetwork_ParamUnitDesc.xml",
        include_str!("../tests/speech/SpeechNetwork_ParamUnitDesc.xml"),
    ),
    (
        "SpeechVol_AudioParam.xml",
        include_str!("../tests/speech/SpeechVol_AudioParam.xml"),
    ),
    (
        "VolumeGainMap_AudioParam.xml",
        include_str!("../tests/speech/VolumeGainMap_AudioParam.xml"),
    ),
    (
        "VolumeGainMapUL_AudioParam.xml",
        include_str!("../tests/speech/VolumeGainMapUL_AudioParam.xml"),
    ),
    (
        "Volume_AudioParam.xml",
        include_str!("../tests/speech/Volume_AudioParam.xml"),
    ),
];
pub const OUTPUTS: [(Local, bool, &str); 4] = [
    (Local::Earpiece, false, "ear"),
    (Local::Speaker, false, "speaker"),
    (Local::Headset, true, "headset"),
    (Local::Headset, false, "headphones"),
];

pub fn fixture() -> Tree {
    let tree = Tree::new();
    for (name, text) in FILES {
        tree.file(name, text);
    }
    tree
}

fn sum(data: &[u8]) -> String {
    let hash = data.iter().fold(0xcbf29ce484222325u64, |acc, &b| {
        (acc ^ u64::from(b)).wrapping_mul(0x100000001b3)
    });
    format!("{hash:016x}")
}

fn compare(dir: &Path, expected: &Path) {
    let start = std::time::Instant::now();
    let mut parameters = Parameters::load(dir).unwrap();
    println!("loaded after {:?}", start.elapsed());
    for (n, (output, mic, name)) in OUTPUTS.into_iter().enumerate() {
        let ours = parameters.block(output, mic).unwrap();
        let theirs = std::fs::read(expected.join(name)).unwrap();
        assert_eq!(ours.len(), theirs.len());
        let first = ours.iter().zip(&theirs).position(|(a, b)| a != b);
        assert_eq!(first, None, "{name} {n}, first difference");
        println!("{name} {} equal", sum(&ours));
        println!("built after {:?}", start.elapsed());
    }
}

/// Not part of the usual run: needs a directory with the files of a phone
/// and the four blocks its own library built from them.
#[test]
#[ignore]
fn blocks_equal_the_original_library() {
    let dir = |key| std::path::PathBuf::from(std::env::var_os(key).unwrap());
    compare(&dir("A22X_AUDIO_PARAM"), &dir("A22X_AUDIO_BLOCKS"));
}

#[test]
fn blocks_of_the_invented_files() {
    let tree = fixture();
    let mut parameters = Parameters::load(tree.path()).unwrap();
    let sums = [
        "c556551ea221aad8",
        "70737cbdfb56cde6",
        "69d7ba297ce29f7b",
        "6d720bb8ebd0f846",
    ];
    for ((output, mic, name), want) in OUTPUTS.into_iter().zip(sums) {
        assert_eq!(sum(&parameters.block(output, mic).unwrap()), want, "{name}");
    }
    // The counter is the only change of a repeated block.
    let first = parameters.block(Local::Speaker, false).unwrap();
    let next = parameters.block(Local::Speaker, false).unwrap();
    let changed: Vec<_> = (0..BLOCK).filter(|&i| first[i] != next[i]).collect();
    assert_eq!((changed, first[0xc0a], next[0xc0a]), (vec![0xc0a], 4, 5));
}

#[test]
fn unusual_files_give_no_block() {
    let replaced = |name: &str, from: &str, to: &str| {
        let tree = fixture();
        let text = std::fs::read_to_string(tree.path().join(name)).unwrap();
        assert!(text.contains(from), "{name} {from}");
        tree.file(name, text.replace(from, to));
        Parameters::load(tree.path())
            .and_then(|mut p| p.block(Local::Speaker, false))
            .is_ok()
    };
    let speech = "Speech_AudioParam.xml";
    assert!(replaced(speech, "invented", "changed"));
    for (name, from, to) in [
        ("AudioParamOptions.xml", "\"3.0\"", "\"3.1\""),
        ("AudioParamOptions.xml", "SPH_PARAM_VERSION", "OTHER"),
        ("SpeechGeneral_AudioParam.xml", "9,10,0,", "9,10,1,"),
        ("SpeechGeneral_AudioParam.xml", "0x1,", ""),
        (speech, "name=\"speech_mode_para_ext\"", "name=\"other\""),
        (speech, "param_id=\"4\"", "param_id=\"x\""),
        (speech, "0x", "0y"),
        ("Speech_ParamUnitDesc.xml", "\"WB\"", "\"XB\""),
        ("SpeechNetwork_ParamUnitDesc.xml", "Network", "Net"),
    ] {
        assert!(!replaced(name, from, to), "{name} {from}");
    }
    let tree = fixture();
    // Too long for its place: an error, never a cut block.
    let words = vec!["1"; 700].join(",");
    let text = std::fs::read_to_string(tree.path().join(speech)).unwrap();
    let text = text.replace(
        "name=\"sph_in_fir\" value=\"",
        &format!("name=\"sph_in_fir\" value=\"{words},"),
    );
    tree.file(speech, text);
    let mut parameters = Parameters::load(tree.path()).unwrap();
    assert!(parameters.block(Local::Speaker, false).is_err());
    assert!(Parameters::load(Path::new("/nonexistent")).is_err());
}

#[test]
fn levels_of_the_invented_files() {
    let tree = fixture();
    let levels = |output, mic| Parameters::levels(tree.path(), output, mic);
    let expected = |pga, uplink, sound| Levels { pga, uplink, sound };
    assert_eq!(
        levels(Local::Speaker, false).unwrap(),
        expected(2, 24, Some((10, -12)))
    );
    assert_eq!(
        levels(Local::Earpiece, false).unwrap(),
        expected(1, 8, None)
    );
    assert_eq!(levels(Local::Headset, true).unwrap(), expected(3, 32, None));
    // The files have no row for headphones without a microphone.
    assert!(levels(Local::Headset, false).is_err());
    // One step louder than the usual -10 is refused.
    let name = "VolumeGainMap_AudioParam.xml";
    let text = std::fs::read_to_string(tree.path().join(name)).unwrap();
    tree.file(name, text.replace("0,-1,-2,-3", "0,-1,-2,-2"));
    assert!(Parameters::levels(tree.path(), Local::Speaker, false).is_err());
    assert!(Parameters::levels(Path::new("/nonexistent"), Local::Speaker, false).is_err());
}

#[test]
fn trial_words() {
    let t = Trial::parse;
    assert_eq!(t(""), Trial::default());
    for text in ["1", "ALL", "speaker,gains", "speaker gains all", "gains"] {
        assert_eq!(t(text), Trial::default(), "{text}");
    }
    let on = |others, gains| Trial {
        speaker: true,
        others,
        gains,
    };
    assert_eq!(t("speaker\n"), on(false, false));
    assert_eq!(t("all"), on(true, false));
    assert_eq!(t(" speaker gains\n"), on(false, true));
    assert!(t("speaker").wants(Local::Speaker) && !t("speaker").wants(Local::Earpiece));
    assert!(t("all").wants(Local::Headset) && !t("").wants(Local::Speaker));
}

/// Every byte of the message with and without a block. Only the place, the
/// length, the mark, the processing mask and the common words may differ.
#[test]
fn message_bytes() {
    let common = [0x101u16, 0x202, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12];
    let debug = [0x3344u16; 16];
    let given = Given {
        index: 0x18000,
        common,
        debug,
    };
    for (id, mute) in [(SPEECH_ON, 0), (ROUTING, 3)] {
        let plain = info(id, RATE, mute).unwrap();
        assert_eq!(info_with(id, RATE, mute, None).unwrap(), plain);
        let named = info_with(id, RATE, mute, Some(&given)).unwrap();
        let mut want = plain;
        want[22 + 4] = 2;
        want[22 + 5] = 1;
        want[22 + 0x12] = 7;
        want[22 + 0x14..22 + 0x1c].copy_from_slice(&[0, 0xc0, 0, 0, 0, 0x80, 1, 0]);
        want[22 + 0x1c..22 + 0x34].copy_from_slice(&[
            1, 1, 2, 2, 3, 0, 4, 0, 5, 0, 6, 0, 7, 0, 8, 0, 9, 0, 10, 0, 11, 0, 12, 0,
        ]);
        want[22 + 0x34..22 + 0x54].copy_from_slice(&[0x44, 0x33].repeat(16));
        assert_eq!(named, want);
    }
}

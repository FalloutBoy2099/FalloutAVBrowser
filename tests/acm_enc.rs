mod common;

use common::{signal, snr_db};
use fallout_av_browser::{acm, acm_enc};

fn enc(samples: &[i16], channels: u16, header: u16, snr: f64, lossless: bool) -> Vec<u8> {
    acm_enc::encode(samples, 22050, channels, header, snr, lossless, &|| false).unwrap()
}

#[test]
fn mono_roundtrip_reaches_the_target_snr() {
    let s = signal(33075, 22050.0, 440.0, 1300.0);
    let bytes = enc(&s, 1, 1, 30.0, false);
    let a = acm::decode(&bytes, false).unwrap();
    assert_eq!((a.channels, a.rate), (1, 22050));
    assert_eq!(a.samples.len(), s.len());
    let snr = snr_db(&s, &a.samples);
    assert!(snr > 27.0, "snr {snr}");
    // Une cible plus haute donne un meilleur signal et un fichier plus gros.
    let better = enc(&s, 1, 1, 40.0, false);
    let a2 = acm::decode(&better, false).unwrap();
    assert!(snr_db(&s, &a2.samples) > snr + 5.0);
    assert!(better.len() > bytes.len());
}

#[test]
fn stereo_roundtrip() {
    let l = signal(30000, 22050.0, 300.0, 900.0);
    let r = signal(30000, 22050.0, 500.0, 2100.0);
    let inter: Vec<i16> = l.iter().zip(&r).flat_map(|(a, b)| [*a, *b]).collect();
    let a = acm::decode(&enc(&inter, 2, 2, 30.0, false), true).unwrap();
    assert_eq!(a.channels, 2);
    assert_eq!(a.samples.len(), inter.len());
    assert!(snr_db(&inter, &a.samples) > 27.0);
}

#[test]
fn fake_stereo_declares_two_channels_for_mono_data() {
    let s = signal(22050, 22050.0, 440.0, 1300.0);
    let bytes = enc(&s, 1, 2, 30.0, false);
    let a = acm::decode(&bytes, false).unwrap();
    assert_eq!(a.header_channels, 2);
    assert_eq!(a.samples.len(), s.len());
}

#[test]
fn lossless_is_exact() {
    let s = signal(20000, 22050.0, 440.0, 1300.0);
    let a = acm::decode(&enc(&s, 1, 1, 30.0, true), false).unwrap();
    assert_eq!(a.samples, s);
    // Un silence complet passe aussi.
    let z = vec![0i16; 5000];
    assert_eq!(acm::decode(&enc(&z, 1, 1, 30.0, true), false).unwrap().samples, z);
}

#[test]
fn errors_and_cancellation() {
    assert!(acm_enc::encode(&[], 22050, 1, 1, 30.0, false, &|| false).is_err());
    assert!(acm_enc::encode(&signal(30000, 22050.0, 440.0, 900.0), 22050, 1, 1, 30.0, false, &|| true).is_err());
}

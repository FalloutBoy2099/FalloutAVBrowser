//! Préférences : conversion structure <-> valeurs (sans toucher au registre).

use fallout_av_browser::app::Settings;
use fallout_av_browser::store;
use std::collections::BTreeMap;

fn sorted(items: Vec<(String, String)>) -> BTreeMap<String, String> {
    items.into_iter().collect()
}

#[test]
fn settings_roundtrip_one_value_per_field() {
    let mut s = Settings { volume: 0.33, favorites: vec!["C:/x y".into(), "D:/Jeux".into()], ..Default::default() };
    s.conv.rate = 22050;
    s.conv.acm_snr = 36.0;
    s.conv.out_dir = Some("D:/out".into());
    let items = sorted(store::to_items(&s));
    assert!(items.contains_key("volume") && items.contains_key("conv.rate") && items.contains_key("conv.mve_goal"));
    assert_eq!(items["conv.rate"], "22050");
    let back: Settings = store::from_items(&items).unwrap();
    assert_eq!(sorted(store::to_items(&back)), items);
}

#[test]
fn unreadable_or_unknown_values_are_ignored() {
    let mut items = sorted(store::to_items(&Settings::default()));
    items.insert("volume".into(), "0.5".into());
    items.insert("theme".into(), "\"Nope\"".into());
    items.insert("speed".into(), "pas du json".into());
    items.insert("inconnu".into(), "1".into());
    items.insert("conv.inconnu".into(), "1".into());
    let s: Settings = store::from_items(&items).unwrap();
    assert_eq!(s.volume, 0.5);
    assert_eq!(s.speed, Settings::default().speed);
    assert!(matches!(s.theme, fallout_av_browser::app::Theme::System));
}

#[test]
fn nothing_stored_means_none() {
    assert!(store::from_items::<Settings>(&BTreeMap::new()).is_none());
}

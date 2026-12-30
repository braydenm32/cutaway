//! Where this computer is, as far as the mains power goes: the lights
//! there flicker in time with it, so a new show starts at a frame rate that
//! suits (25 where it's 50 Hz, 30 where it's 60 Hz). Worked out from the
//! computer's own time zone, then its language and region: nothing's looked
//! up on the internet.

/// The rate a new show starts at where it can't be told.
pub const USUAL_FPS: u32 = 30;

/// Time zones on 60 Hz, or (an area with a "/" at the end) all of an area's
/// but those in `FIFTY`. Japan has both, 50 Hz in the east and 60 Hz in the
/// west, with one time zone: its TV has always been 30 frames a second, so
/// it's with these.
const SIXTY: &[&str] = &[
    "America/", "US/", "Canada/", "Mexico/", "Brazil/", "Atlantic/Bermuda", "Cuba", "Navajo",
    "Asia/Seoul", "Asia/Pyongyang", "Asia/Taipei", "Asia/Manila", "Asia/Riyadh", "Asia/Tokyo", "Japan", "ROK", "ROC",
    "Pacific/Honolulu", "Pacific/Johnston", "Pacific/Guam", "Pacific/Saipan", "Pacific/Pago_Pago", "Pacific/Samoa", "Pacific/Midway", "Pacific/Wake", "Pacific/Palau",
    "Pacific/Majuro", "Pacific/Kwajalein", "Kwajalein", "Pacific/Chuuk", "Pacific/Truk", "Pacific/Yap", "Pacific/Pohnpei", "Pacific/Ponape", "Pacific/Kosrae", "Pacific/Tahiti", "Pacific/Marquesas", "Pacific/Gambier",
];

/// Time zones on 50 Hz, the same way.
const FIFTY: &[&str] = &[
    "Europe/", "Africa/", "Asia/", "Australia/", "Indian/", "Atlantic/", "Pacific/", "Arctic/",
    "America/Argentina/", "America/Buenos_Aires", "America/Catamarca", "America/Cordoba", "America/Jujuy", "America/Mendoza", "America/Rosario",
    "America/Asuncion", "America/Barbados", "America/Cayenne", "America/Curacao", "America/Dominica", "America/Godthab", "America/Nuuk", "America/Scoresbysund", "America/Danmarkshavn",
    "America/Grenada", "America/Guadeloupe", "America/Jamaica", "America/La_Paz", "America/Martinique", "America/Miquelon", "America/Montevideo", "America/Punta_Arenas", "America/Coyhaique", "America/Santiago",
    "America/St_Lucia", "America/St_Vincent", "Chile/", "Jamaica", "GB", "GB-Eire", "Eire", "NZ", "NZ-CHAT", "Portugal", "Poland", "Turkey", "Iceland", "Israel", "Egypt", "Libya", "Iran", "PRC", "Hongkong", "Singapore",
];

/// Countries and territories on 60 Hz (Japan: see `SIXTY`). The rest of the
/// world is on 50.
const SIXTY_COUNTRIES: &[&str] = &[
    "US", "CA", "MX", "BZ", "CR", "GT", "HN", "NI", "PA", "SV", "BS", "BM", "CU", "DO", "HT", "KN", "KY", "AG", "AI", "AW", "MS", "PR", "TC", "TT", "VG", "VI", "BR", "CO", "EC", "GY", "PE", "SR", "VE",
    "JP", "KR", "KP", "PH", "SA", "TW", "AS", "FM", "GU", "MH", "MP", "PF", "PW", "UM",
];

/// The mains frequency for a time zone ("Australia/Sydney"), if it says.
fn zone_hz(zone: &str) -> Option<u32> {
    let zone = zone.trim();
    // (The closest match counts: "America/Santiago" before "America/".)
    let best = |list: &[&str]| list.iter().filter(|z| if z.ends_with('/') { zone.starts_with(**z) } else { zone == **z }).map(|z| z.len()).max();
    match (best(SIXTY), best(FIFTY)) {
        (None, None) => None,
        (sixty, fifty) => Some(if sixty > fifty { 60 } else { 50 }),
    }
}

/// The mains frequency for a language and region ("en-AU", "de_DE.UTF-8"),
/// if there's a country in it.
fn locale_hz(locale: &str) -> Option<u32> {
    let locale = locale.split(['.', '@']).next().unwrap_or("");
    let country = locale.split(['-', '_']).skip(1).find(|p| p.len() == 2 && p.chars().all(|c| c.is_ascii_alphabetic()))?.to_ascii_uppercase();
    Some(if SIXTY_COUNTRIES.contains(&country.as_str()) { 60 } else { 50 })
}

/// 50 or 60 Hz where this computer is. The time zone first: a computer in
/// Sydney is often left in American English. None: neither says.
fn hz_for(zone: Option<&str>, locale: Option<&str>) -> Option<u32> {
    zone.and_then(zone_hz).or_else(|| locale.and_then(locale_hz))
}

pub fn mains_hz() -> Option<u32> {
    static HZ: std::sync::OnceLock<Option<u32>> = std::sync::OnceLock::new();
    *HZ.get_or_init(|| {
        // (CUTAWAY_UI_TEST_ZONE: somewhere else, for tests by hand.)
        let zone = std::env::var("CUTAWAY_UI_TEST_ZONE").ok().or_else(|| iana_time_zone::get_timezone().ok());
        hz_for(zone.as_deref(), sys_locale::get_locale().as_deref())
    })
}

/// The frame rate a new show starts at on `hz` mains.
pub fn fps_for(hz: Option<u32>) -> u32 {
    if hz == Some(50) { 25 } else { USUAL_FPS }
}

/// What the first-show guide says about a show's frame rate.
pub fn about_rate(fps: u32, hz: Option<u32>) -> String {
    let change = "Change it in Scenes › Other ▾ › Program picture";
    match hz {
        Some(50) if matches!(fps, 25 | 50 | 100) => format!("Your show is {fps} frames a second, which suits lights on 50 Hz mains power, as here. Set your cameras to 25 or 50 too. {change}."),
        Some(60) if matches!(fps, 30 | 60 | 120) => format!("Your show is {fps} frames a second, which suits lights on 60 Hz mains power, as here. Set your cameras to 30 or 60 too. {change}."),
        Some(hz) => format!("Your show is {fps} frames a second. Mains power is {hz} Hz here, so {} usually suits the lights better. {change}.", if hz == 50 { "25 or 50" } else { "30 or 60" }),
        None => format!("Your show is {fps} frames a second. Where mains power is 50 Hz (Australia, the UK, Europe), 25 or 50 usually suits the lights better. {change}."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A new show's rate, by time zone and by region alone (audit L4).
    #[test]
    fn a_new_shows_rate_suits_the_lights_where_it_is() {
        for (zone, locale, fps) in [
            ("Australia/Sydney", "en-AU", 25),
            ("Australia/Perth", "en-AU", 25),
            ("Europe/London", "en-GB", 25),
            ("Europe/Berlin", "de-DE", 25),
            ("Asia/Kolkata", "hi-IN", 25),
            ("Asia/Calcutta", "en-IN", 25),
            ("Asia/Shanghai", "zh-Hans-CN", 25),
            ("Pacific/Auckland", "en-NZ", 25),
            ("Africa/Johannesburg", "en-ZA", 25),
            ("America/Argentina/Buenos_Aires", "es-AR", 25),
            ("America/Santiago", "es-CL", 25),
            ("America/New_York", "en-US", 30),
            ("America/Los_Angeles", "en_US.UTF-8", 30),
            ("America/Toronto", "fr-CA", 30),
            ("America/Sao_Paulo", "pt-BR", 30),
            ("Asia/Seoul", "ko-KR", 30),
            ("Asia/Taipei", "zh-Hant-TW", 30),
            ("Asia/Manila", "fil-PH", 30),
            // Both, half and half: TV there is 30.
            ("Asia/Tokyo", "ja-JP", 30),
        ] {
            assert_eq!(fps_for(hz_for(Some(zone), None)), fps, "{zone}");
            assert_eq!(fps_for(hz_for(None, Some(locale))), fps, "{locale}");
        }
        // American English in Sydney: the lights are Sydney's. And the
        // other way round.
        assert_eq!(hz_for(Some("Australia/Sydney"), Some("en-US")), Some(50));
        assert_eq!(hz_for(Some("America/Chicago"), Some("en-AU")), Some(60));
        // A zone that isn't a place leaves it to the region; nothing known: 30.
        assert_eq!(hz_for(Some("Etc/UTC"), Some("en-AU")), Some(50));
        for (zone, locale) in [(None, None), (Some("Etc/UTC"), Some("en")), (Some("UTC"), Some("C")), (Some(""), Some("en-001")), (None, Some("C.UTF-8"))] {
            assert_eq!(hz_for(zone, locale), None, "{zone:?} {locale:?}");
            assert_eq!(fps_for(hz_for(zone, locale)), 30);
        }
    }

    #[test]
    fn the_guide_says_what_was_chosen_and_why() {
        assert!(about_rate(25, Some(50)).starts_with("Your show is 25 frames a second, which suits"));
        assert!(about_rate(50, Some(50)).contains("which suits"));
        assert!(about_rate(30, Some(60)).contains("which suits"));
        // An older show, still at 30: it stays, and says what would suit.
        assert!(about_rate(30, Some(50)).contains("so 25 or 50 usually suits"));
        assert!(about_rate(24, Some(60)).contains("so 30 or 60 usually suits"));
        assert!(about_rate(30, None).contains("Where mains power is 50 Hz"));
        for t in [about_rate(25, Some(50)), about_rate(30, Some(50)), about_rate(30, None)] {
            assert!(t.ends_with("Change it in Scenes › Other ▾ › Program picture."), "{t}");
        }
    }
}

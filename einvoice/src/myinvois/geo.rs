//! Mapping Core Address location codes (ISO 3166-1 alpha-2 country and
//! GeoNames `MY.xx` FIPS admin1 codes) to MyInvois state and country codes.

pub(super) fn country_code(iso: &str) -> Option<&'static str> {
    match iso.trim().to_ascii_uppercase().as_str() {
        "MY" | "MYS" => Some("MYS"),
        "SG" | "SGP" => Some("SGP"),
        "ID" | "IDN" => Some("IDN"),
        "TH" | "THA" => Some("THA"),
        "BN" | "BRN" => Some("BRN"),
        "PH" | "PHL" => Some("PHL"),
        "VN" | "VNM" => Some("VNM"),
        "US" | "USA" => Some("USA"),
        "GB" | "GBR" => Some("GBR"),
        "AU" | "AUS" => Some("AUS"),
        "NZ" | "NZL" => Some("NZL"),
        "CA" | "CAN" => Some("CAN"),
        "CN" | "CHN" => Some("CHN"),
        "HK" | "HKG" => Some("HKG"),
        "TW" | "TWN" => Some("TWN"),
        "JP" | "JPN" => Some("JPN"),
        "KR" | "KOR" => Some("KOR"),
        "IN" | "IND" => Some("IND"),
        "DE" | "DEU" => Some("DEU"),
        "FR" | "FRA" => Some("FRA"),
        "NL" | "NLD" => Some("NLD"),
        "CH" | "CHE" => Some("CHE"),
        "AE" | "ARE" => Some("ARE"),
        "SA" | "SAU" => Some("SAU"),
        _ => None,
    }
}

/// Maps a canonical GeoNames Malaysia admin1 code (`MY.01`..`MY.17`) to the
/// corresponding MyInvois two-digit state code (`01`..`16`). Note that
/// GeoNames uses FIPS 10-4 numbering where e.g. Selangor is `MY.12` (MyInvois
/// `10`) and Sabah is `MY.16` (MyInvois `12`), so bare numbers are never
/// guessed.
pub(super) fn state_code(admin1: &str) -> Option<&'static str> {
    match admin1.trim().to_ascii_uppercase().as_str() {
        "MY.01" => Some("01"), // Johor
        "MY.02" => Some("02"), // Kedah
        "MY.03" => Some("03"), // Kelantan
        "MY.04" => Some("04"), // Melaka
        "MY.05" => Some("05"), // Negeri Sembilan
        "MY.06" => Some("06"), // Pahang
        "MY.07" => Some("08"), // Perak
        "MY.08" => Some("09"), // Perlis
        "MY.09" => Some("07"), // Pulau Pinang (Penang)
        "MY.11" => Some("13"), // Sarawak
        "MY.12" => Some("10"), // Selangor
        "MY.13" => Some("11"), // Terengganu
        "MY.14" => Some("14"), // Wilayah Persekutuan Kuala Lumpur
        "MY.15" => Some("15"), // Wilayah Persekutuan Labuan
        "MY.16" => Some("12"), // Sabah
        "MY.17" => Some("16"), // Wilayah Persekutuan Putrajaya
        _ => None,
    }
}

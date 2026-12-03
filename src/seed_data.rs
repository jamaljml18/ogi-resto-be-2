use regex::Regex;
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::sync::OnceLock;

pub const CATEGORIES: [&str; 4] = ["Karbohidrat", "Sayur", "Lauk", "Alat Makan"];

pub const DAYS_OF_WEEK: [&str; 7] = [
    "Senin", "Selasa", "Rabu", "Kamis", "Jumat", "Sabtu", "Minggu",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MenuItem {
    pub id: String,
    pub name: String,
    pub price: i64,
    pub category: String,
    #[serde(default = "default_true")]
    pub is_active: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_at: Option<String>,
}

fn default_true() -> bool {
    true
}

pub fn initial_menus() -> Vec<MenuItem> {
    let raw: &[(&str, &str, i64, &str)] = &[
        // 1. KARBOHIDRAT
        ("m-1", "Nasi 1 Porsi", 5000, "Karbohidrat"),
        ("m-2", "Nasi 1/2 Porsi", 3000, "Karbohidrat"),
        ("m-14", "Mie goreng", 3000, "Karbohidrat"),
        ("m-36", "Kwetiau goreng", 3000, "Karbohidrat"),
        ("m-37", "Bihun goreng", 3000, "Karbohidrat"),
        ("m-30", "Sambal goreng kentang", 3000, "Karbohidrat"),
        ("m-31", "Kentang mustopa", 3000, "Karbohidrat"),
        // 2. SAYUR
        ("m-3", "Oseng tahu", 3000, "Sayur"),
        ("m-4", "Oseng kangkung", 3000, "Sayur"),
        ("m-5", "Lodeh nangka", 3000, "Sayur"),
        ("m-6", "Capcay", 3000, "Sayur"),
        ("m-7", "Oseng tahu sawi ijo", 3000, "Sayur"),
        ("m-8", "Oseng kacang", 3000, "Sayur"),
        ("m-9", "Oseng labu siam", 3000, "Sayur"),
        ("m-10", "Oseng tahu toge", 3000, "Sayur"),
        ("m-11", "Oseng pare", 3000, "Sayur"),
        ("m-12", "Bening bayam", 3000, "Sayur"),
        ("m-13", "Sayur sop", 3000, "Sayur"),
        ("m-28", "Terong balado", 3000, "Sayur"),
        ("m-29", "Semur jengkol", 4000, "Sayur"),
        // 3. LAUK
        ("m-15", "Orek tempe", 3000, "Lauk"),
        ("m-16", "Kikil", 3000, "Lauk"),
        ("m-17", "Usus", 3000, "Lauk"),
        ("m-18", "Telur balado", 4000, "Lauk"),
        ("m-19", "Telur ceplok", 4000, "Lauk"),
        ("m-20", "Telur dadar", 4000, "Lauk"),
        ("m-21", "Ayam balado", 8000, "Lauk"),
        ("m-22", "Ati balado", 5000, "Lauk"),
        ("m-23", "Cue tongkol", 4000, "Lauk"),
        ("m-24", "Lele goreng", 6000, "Lauk"),
        ("m-25", "Bawal goreng", 6000, "Lauk"),
        ("m-26", "Bandeng goreng", 6000, "Lauk"),
        ("m-27", "Cumi balado", 5000, "Lauk"),
        ("m-32", "Teri kering balado", 3000, "Lauk"),
        ("m-33", "Tahu bacem", 2000, "Lauk"),
        ("m-34", "Tempe bacem", 2000, "Lauk"),
        ("m-35", "Ayam kecap", 8000, "Lauk"),
        ("m-38", "Lele balado", 6000, "Lauk"),
        ("m-39", "Bawal balado", 6000, "Lauk"),
        ("m-40", "Tumis asin japu", 4000, "Lauk"),
        ("m-41", "Rica-rica ayam", 5000, "Lauk"),
        ("m-42", "Tahu goreng", 2000, "Lauk"),
        ("m-43", "Tempe goreng", 2000, "Lauk"),
        ("m-44", "Gorengan", 2000, "Lauk"),
        ("m-46", "Opor Ayam", 8000, "Lauk"),
        ("m-47", "Ayam Goreng", 8000, "Lauk"),
        // 4. ALAT MAKAN
        ("m-45", "Sendok", 0, "Alat Makan"),
    ];

    raw.iter()
        .map(|(id, name, price, category)| MenuItem {
            id: (*id).to_string(),
            name: (*name).to_string(),
            price: *price,
            category: (*category).to_string(),
            is_active: true,
            created_at: None,
        })
        .collect()
}

fn category_order(category: &str) -> u32 {
    match category {
        "Karbohidrat" => 1,
        "Sayur" => 2,
        "Lauk" => 3,
        "Alat Makan" => 4,
        _ => 99,
    }
}

fn menu_id_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)^m-(\d+)(.*)$").expect("valid menu id regex"))
}

pub fn parse_menu_id(id: &str) -> (u64, String) {
    if let Some(caps) = menu_id_regex().captures(id) {
        let num = caps
            .get(1)
            .and_then(|m| m.as_str().parse::<u64>().ok())
            .unwrap_or(999_999);
        let suffix = caps.get(2).map(|m| m.as_str()).unwrap_or("").to_string();
        (num, suffix)
    } else {
        (999_999, id.to_string())
    }
}

pub fn sort_menus_naturally(mut menus: Vec<MenuItem>) -> Vec<MenuItem> {
    menus.sort_by(|a, b| {
        let cat_cmp = category_order(&a.category).cmp(&category_order(&b.category));
        if cat_cmp != Ordering::Equal {
            return cat_cmp;
        }
        let (num_a, suf_a) = parse_menu_id(&a.id);
        let (num_b, suf_b) = parse_menu_id(&b.id);
        let num_cmp = num_a.cmp(&num_b);
        if num_cmp != Ordering::Equal {
            return num_cmp;
        }
        suf_a.cmp(&suf_b)
    });
    menus
}

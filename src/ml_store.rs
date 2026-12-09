use crate::error::{problem, ApiError};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};

pub const NON_FOOD_CATEGORIES: &[&str] = &["alat makan", "perlengkapan"];

pub fn is_food_menu(menu: &Value) -> bool {
    let active = menu
        .get("is_active")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    if !active {
        return false;
    }
    let category = menu
        .get("category")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_lowercase();
    !NON_FOOD_CATEGORIES.iter().any(|c| *c == category)
}

pub fn validate_recommendation_event(payload: &Value) -> Result<Value, ApiError> {
    let event_id = payload
        .get("event_id")
        .or_else(|| payload.get("eventId"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or("");
    if event_id.is_empty() || event_id.len() > 120 {
        return Err(problem(400, "event_id wajib diisi (maksimal 120 karakter)."));
    }

    let event_type = payload
        .get("event_type")
        .or_else(|| payload.get("eventType"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or("");
    if !matches!(event_type, "impression" | "click" | "add_to_cart") {
        return Err(problem(
            400,
            "event_type harus impression, click, atau add_to_cart; purchase hanya dicatat server.",
        ));
    }

    let menu_id = payload
        .get("menu_id")
        .or_else(|| payload.get("menuId"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or("");
    if menu_id.is_empty() || menu_id.len() > 50 {
        return Err(problem(400, "menu_id wajib diisi."));
    }

    let request_id = payload
        .get("request_id")
        .or_else(|| payload.get("requestId"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or("");
    if request_id.is_empty() || request_id.len() > 80 {
        return Err(problem(400, "request_id wajib diisi."));
    }

    let model_version = payload
        .get("model_version")
        .or_else(|| payload.get("modelVersion"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .unwrap_or("popular_baseline");

    let source = payload
        .get("source")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .unwrap_or("popular_baseline");

    let order_number = payload
        .get("order_number")
        .or_else(|| payload.get("orderNumber"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|v| !v.is_empty());

    let order_date = payload
        .get("order_date")
        .or_else(|| payload.get("orderDate"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|v| !v.is_empty());

    Ok(json!({
        "event_id": event_id,
        "menu_id": menu_id,
        "event_type": event_type,
        "request_id": request_id,
        "model_version": model_version,
        "source": source,
        "order_number": order_number,
        "order_date": order_date,
    }))
}

/// Computes live Popularity Baseline ranking strictly from valid orders and available food menus.
/// Never claims personalization; clearly labels every item as `popular_baseline` or `new_menu_boost`.
pub fn build_popular_fallback_recommendations(
    available_menus: &[Value],
    orders: &[Value],
    limit: usize,
) -> Vec<Value> {
    let food_menus: Vec<&Value> = available_menus
        .iter()
        .filter(|m| is_food_menu(m))
        .collect();
    if food_menus.is_empty() {
        return Vec::new();
    }

    let mut counts: HashMap<String, i64> = HashMap::new();
    for order in orders {
        if let Some(items) = order.get("items").and_then(|v| v.as_array()) {
            for item in items {
                if item.get("_meta").and_then(|v| v.as_bool()).unwrap_or(false) {
                    continue;
                }
                let id = item
                    .get("id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim();
                let qty = item
                    .get("qty")
                    .and_then(|v| v.as_i64())
                    .unwrap_or(1)
                    .max(1);
                if !id.is_empty() {
                    *counts.entry(id.to_string()).or_insert(0) += qty;
                }
            }
        }
    }

    let mut ranked: Vec<(&Value, i64)> = food_menus
        .iter()
        .map(|menu| {
            let id = menu.get("id").and_then(|v| v.as_str()).unwrap_or("");
            (*menu, *counts.get(id).unwrap_or(&0))
        })
        .collect();

    ranked.sort_by(|a, b| {
        b.1.cmp(&a.1).then_with(|| {
            let an = a.0.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let bn = b.0.get("name").and_then(|v| v.as_str()).unwrap_or("");
            an.cmp(bn)
        })
    });

    let mut selected: Vec<Value> = Vec::new();
    let mut picked_ids: HashSet<String> = HashSet::new();

    // Reserve up to 1 slot for a brand-new menu (0 historical orders) when popular menus exist
    let has_popular = ranked.iter().any(|(_, c)| *c > 0);
    let new_menu_candidate = if has_popular {
        ranked.iter().rev().find(|(_, c)| *c == 0).map(|(m, _)| *m)
    } else {
        None
    };

    let main_slots = if new_menu_candidate.is_some() && limit >= 3 {
        limit - 1
    } else {
        limit
    };

    for (menu, count) in ranked.into_iter().take(main_slots) {
        let id = menu
            .get("id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        if id.is_empty() || !picked_ids.insert(id.clone()) {
            continue;
        }
        let reason_text = if count > 0 {
            "Menu populer yang tersedia pada jadwal pilihan Anda"
        } else {
            "Pilihan menu aktif yang tersedia hari ini"
        };
        selected.push(json!({
            "menu_id": id,
            "name": menu.get("name").cloned().unwrap_or(json!("")),
            "price": menu.get("price").cloned().unwrap_or(json!(0)),
            "category": menu.get("category").cloned().unwrap_or(json!("Lainnya")),
            "score": count as f64,
            "rank": selected.len() + 1,
            "source": "popular_baseline",
            "reason_code": if count > 0 { "popular_available" } else { "available_default" },
            "reason_text": reason_text,
        }));
    }

    if let Some(new_menu) = new_menu_candidate {
        let id = new_menu
            .get("id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        if !id.is_empty() && picked_ids.insert(id.clone()) {
            selected.push(json!({
                "menu_id": id,
                "name": new_menu.get("name").cloned().unwrap_or(json!("")),
                "price": new_menu.get("price").cloned().unwrap_or(json!(0)),
                "category": new_menu.get("category").cloned().unwrap_or(json!("Lainnya")),
                "score": 0.0,
                "rank": selected.len() + 1,
                "source": "new_menu_boost",
                "reason_code": "new_menu_discovery",
                "reason_text": "Menu baru yang tersedia untuk dicoba",
            }));
        }
    }

    selected
}

/// Filters precomputed ML recommendations against live active menus on the chosen day/date,
/// preserving live operational prices and appending popular fallback / new-menu discovery if needed.
pub fn filter_and_hydrate_ml_recommendations(
    ml_rows: &[Value],
    available_menus: &[Value],
    orders: &[Value],
    limit: usize,
) -> Vec<Value> {
    let menu_map: HashMap<String, &Value> = available_menus
        .iter()
        .filter(|m| is_food_menu(m))
        .filter_map(|m| {
            m.get("id")
                .and_then(|v| v.as_str())
                .map(|id| (id.to_string(), m))
        })
        .collect();

    if menu_map.is_empty() {
        return Vec::new();
    }

    let mut out: Vec<Value> = Vec::new();
    let mut used: HashSet<String> = HashSet::new();

    for row in ml_rows {
        if out.len() >= limit {
            break;
        }
        let menu_id = row
            .get("menu_id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim();
        let Some(menu) = menu_map.get(menu_id) else {
            continue;
        };
        if !used.insert(menu_id.to_string()) {
            continue;
        }
        let source = row
            .get("source")
            .and_then(|v| v.as_str())
            .unwrap_or("item_cf");
        let reason_code = row
            .get("reason_code")
            .and_then(|v| v.as_str())
            .unwrap_or("collaborative_filtering");
        let reason_text = row
            .get("reason_text")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(if source == "popular_baseline" {
                "Menu populer yang tersedia pada jadwal pilihan Anda"
            } else {
                "Cocok dengan pola pesanan Anda sebelumnya"
            });

        out.push(json!({
            "menu_id": menu_id,
            "name": menu.get("name").cloned().unwrap_or(json!("")),
            "price": menu.get("price").cloned().unwrap_or(json!(0)),
            "category": menu.get("category").cloned().unwrap_or(json!("Lainnya")),
            "score": row.get("score").and_then(|v| v.as_f64()).unwrap_or(0.0),
            "rank": out.len() + 1,
            "source": source,
            "reason_code": reason_code,
            "reason_text": reason_text,
        }));
    }

    if out.len() < limit {
        let fallback = build_popular_fallback_recommendations(available_menus, orders, limit);
        for item in fallback {
            if out.len() >= limit {
                break;
            }
            let menu_id = item
                .get("menu_id")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            if used.insert(menu_id) {
                let mut obj = item;
                if let Some(map) = obj.as_object_mut() {
                    map.insert("rank".to_string(), json!(out.len() + 1));
                }
                out.push(obj);
            }
        }
    }

    out
}


/// Shared by local admin/webhook settlement and attribution registration; idempotent.
pub fn emit_local_purchase_events(store: &mut Value, number: &str) {
    let order = store.get("orders").and_then(Value::as_array).and_then(|rows| rows.iter().find(|o| o["order_number"].as_str() == Some(number))).cloned();
    let Some(order) = order else { return; };
    let attrs = store.get("ml_order_attributions").and_then(Value::as_array).cloned().unwrap_or_default();
    if !store["ml_recommendation_events"].is_array() { store["ml_recommendation_events"] = json!([]); }
    for mut ev in attrs {
        if ev["order_number"].as_str() != Some(number) || ev.get("customer_id").unwrap_or(&Value::Null) != order.get("customer_id").unwrap_or(&Value::Null) { continue; }
        let events = store["ml_recommendation_events"].as_array_mut().unwrap();
        if events.iter().any(|e| e["event_id"] == ev["event_id"]) { continue; }
        ev["created_at"] = json!(chrono::Utc::now().to_rfc3339());
        events.push(ev);
    }
}

use crate::kasbon::{employee_key, payment_method};
use chrono::DateTime;
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};

fn amount(v: Option<&Value>) -> i64 {
    let Some(v) = v else { return 0 };
    if let Some(i) = v.as_i64() {
        return i;
    }
    if let Some(f) = v.as_f64() {
        if f.is_finite() {
            return f as i64;
        }
    }
    if let Some(s) = v.as_str() {
        if let Ok(f) = s.trim().parse::<f64>() {
            if f.is_finite() {
                return f as i64;
            }
        }
    }
    0
}

fn parse_ts(s: &str) -> i64 {
    DateTime::parse_from_rfc3339(s)
        .map(|dt| dt.timestamp_millis())
        .unwrap_or(0)
}

struct GroupAcc {
    base: Map<String, Value>,
    group_key: String,
    order_count: u64,
    order_numbers: Vec<String>,
    total_price: i64,
    cash_total: i64,
    kasbon_total: i64,
    created_at: String,
    items_order: Vec<String>,
    items_map: HashMap<String, (String, i64, i64, i64)>,
    locations: Vec<String>,
    locations_seen: HashSet<String>,
    days: Vec<String>,
    days_seen: HashSet<String>,
    methods: Vec<String>,
    methods_seen: HashSet<String>,
    notes: Vec<String>,
}

pub fn group_orders_by_customer_day(orders: &[Value]) -> Vec<Value> {
    let mut order_keys: Vec<String> = Vec::new();
    let mut groups: HashMap<String, GroupAcc> = HashMap::new();

    for (index, original) in orders.iter().enumerate() {
        let mut obj = original.as_object().cloned().unwrap_or_default();
        let user_name = obj
            .get("user_name")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .or_else(|| obj.get("userName").and_then(Value::as_str))
            .unwrap_or("")
            .to_string();
        let created_at = obj
            .get("created_at")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let order_date = obj
            .get("order_date")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .or_else(|| obj.get("orderDate").and_then(Value::as_str).filter(|s| !s.is_empty()))
            .map(|s| s.to_string())
            .unwrap_or_else(|| created_at.chars().take(10).collect());
        let total_price = amount(obj.get("total_price").or_else(|| obj.get("totalPrice")));

        obj.insert("user_name".to_string(), Value::String(user_name.clone()));
        obj.insert("order_date".to_string(), Value::String(order_date.clone()));
        obj.insert("total_price".to_string(), Value::from(total_price));

        let company = obj.get("company").and_then(Value::as_str).unwrap_or("");
        let division = obj.get("division").and_then(Value::as_str).unwrap_or("");

        let id_fallback = obj
            .get("order_number")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .or_else(|| {
                obj.get("id").map(|v| match v {
                    Value::String(s) => s.clone(),
                    other => other.to_string(),
                })
            });

        let date_key = if !order_date.is_empty() {
            order_date.clone()
        } else {
            format!(
                "undated:{}",
                id_fallback.clone().unwrap_or_else(|| index.to_string())
            )
        };

        let ek = employee_key(&user_name, company, division);
        let key = serde_json::to_string(&[ek.as_str(), date_key.as_str()]).unwrap_or_default();

        if !groups.contains_key(&key) {
            order_keys.push(key.clone());
            groups.insert(
                key.clone(),
                GroupAcc {
                    base: obj.clone(),
                    group_key: key.clone(),
                    order_count: 0,
                    order_numbers: Vec::new(),
                    total_price: 0,
                    cash_total: 0,
                    kasbon_total: 0,
                    created_at: created_at.clone(),
                    items_order: Vec::new(),
                    items_map: HashMap::new(),
                    locations: Vec::new(),
                    locations_seen: HashSet::new(),
                    days: Vec::new(),
                    days_seen: HashSet::new(),
                    methods: Vec::new(),
                    methods_seen: HashSet::new(),
                    notes: Vec::new(),
                },
            );
        }

        let group = groups.get_mut(&key).expect("group exists");
        let number = id_fallback.unwrap_or_else(|| format!("Pesanan {}", index + 1));
        let method = payment_method(original);

        group.order_count += 1;
        group.order_numbers.push(number.clone());
        group.total_price += total_price;
        if method == "Kasbon" {
            group.kasbon_total += total_price;
        } else {
            group.cash_total += total_price;
        }

        if group.methods_seen.insert(method.clone()) {
            group.methods.push(method);
        }

        if let Some(loc) = obj.get("location").and_then(Value::as_str).filter(|s| !s.is_empty()) {
            if group.locations_seen.insert(loc.to_string()) {
                group.locations.push(loc.to_string());
            }
        }

        if let Some(day) = obj
            .get("order_day")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .or_else(|| obj.get("orderDay").and_then(Value::as_str).filter(|s| !s.is_empty()))
        {
            if group.days_seen.insert(day.to_string()) {
                group.days.push(day.to_string());
            }
        }

        let meta_note = obj
            .get("items")
            .and_then(Value::as_array)
            .and_then(|arr| {
                arr.iter()
                    .find(|it| it.get("_meta").and_then(Value::as_bool).unwrap_or(false))
            })
            .and_then(|m| m.get("notes"))
            .and_then(Value::as_str);

        let note = obj
            .get("notes")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .or_else(|| meta_note.filter(|s| !s.is_empty()));

        if let Some(n) = note {
            group.notes.push(format!("{number}: {n}"));
        }

        if parse_ts(&created_at) > parse_ts(&group.created_at) {
            group.created_at = created_at;
        }

        if let Some(items) = obj.get("items").and_then(Value::as_array) {
            for item in items {
                if !item.is_object()
                    || item.get("_meta").and_then(Value::as_bool).unwrap_or(false)
                {
                    continue;
                }
                let qty = amount(item.get("qty"));
                let price = amount(item.get("price"));
                if qty <= 0 {
                    continue;
                }
                let name = item
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let item_key = serde_json::to_string(&(name.as_str(), price)).unwrap_or_default();
                let subtotal = match item.get("subtotal") {
                    None | Some(Value::Null) => price * qty,
                    Some(v) => amount(Some(v)),
                };
                if !group.items_map.contains_key(&item_key) {
                    group.items_order.push(item_key.clone());
                    group.items_map.insert(item_key.clone(), (name, price, 0, 0));
                }
                let agg = group.items_map.get_mut(&item_key).expect("item exists");
                agg.2 += qty;
                agg.3 += subtotal;
            }
        }
    }

    order_keys
        .into_iter()
        .filter_map(|k| groups.remove(&k))
        .map(|g| {
            let mut row = g.base;
            let items: Vec<Value> = g
                .items_order
                .into_iter()
                .filter_map(|ik| g.items_map.get(&ik))
                .map(|(name, price, qty, subtotal)| {
                    serde_json::json!({
                        "name": name,
                        "price": price,
                        "qty": qty,
                        "subtotal": subtotal
                    })
                })
                .collect();

            row.insert("_group_key".to_string(), Value::String(g.group_key));
            row.insert("order_count".to_string(), Value::from(g.order_count));
            row.insert(
                "order_numbers".to_string(),
                Value::Array(g.order_numbers.into_iter().map(Value::String).collect()),
            );
            row.insert("total_price".to_string(), Value::from(g.total_price));
            row.insert("cash_total".to_string(), Value::from(g.cash_total));
            row.insert("kasbon_total".to_string(), Value::from(g.kasbon_total));
            row.insert("created_at".to_string(), Value::String(g.created_at));
            row.insert("items".to_string(), Value::Array(items));
            row.insert("location".to_string(), Value::String(g.locations.join(" / ")));
            row.insert("order_day".to_string(), Value::String(g.days.join(" / ")));
            row.insert("notes".to_string(), Value::String(g.notes.join(" | ")));
            row.insert(
                "payment_method".to_string(),
                Value::String(g.methods.join(" / ")),
            );
            row.insert(
                "payment_methods".to_string(),
                Value::Array(g.methods.into_iter().map(Value::String).collect()),
            );
            Value::Object(row)
        })
        .collect()
}

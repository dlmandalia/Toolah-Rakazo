use crate::dictionary::FORMS;
use regex::Regex;
use rust_decimal::Decimal;
use serde_json::{Value, json};
use std::str::FromStr;
use std::sync::LazyLock;

fn decimal(input: &Value, field: &str) -> Result<Decimal, String> {
    let value = &input[field];
    let s = if value.is_number() {
        value.to_string()
    } else {
        value
            .as_str()
            .ok_or_else(|| format!("Missing {field}"))?
            .to_owned()
    };
    Decimal::from_str(&s)
        .or_else(|_| Decimal::from_scientific(&s))
        .map_err(|_| format!("Invalid {field}"))
}

pub fn price(input: &Value) -> Result<Value, String> {
    let gold = match input["metal"].as_str() {
        Some("gold") => true,
        Some("silver") => false,
        _ => return Err("Specify gold or silver".into()),
    };
    let kg = decimal(input, "kg")?;
    if kg <= Decimal::ZERO {
        return Err("Weight must be positive".into());
    }
    let gst = Decimal::new(103, 2);
    let overflow = "Price outside supported decimal range";
    let (base, inclusive) = match input["method"].as_str() {
        Some("direct") => {
            let rate = decimal(input, "direct")?;
            match input["gst_included"].as_bool() {
                Some(true) => (rate.checked_div(gst).ok_or(overflow)?, rate),
                Some(false) => (rate, rate.checked_mul(gst).ok_or(overflow)?),
                None => return Err("Is the quoted direct price GST-inclusive?".into()),
            }
        }
        Some("mcx") => {
            let base = decimal(input, "mcx")?
                .checked_add(decimal(input, "premium")?)
                .ok_or(overflow)?;
            (base, base.checked_mul(gst).ok_or(overflow)?)
        }
        Some("spot") => {
            let spot = decimal(input, "spot")?;
            let adjusted = spot
                .checked_add(decimal(input, "adjustment")?)
                .ok_or(overflow)?;
            let fx = decimal(input, "fx")?;
            let duty = decimal(input, "duty")?;
            if spot <= Decimal::ZERO
                || adjusted <= Decimal::ZERO
                || fx <= Decimal::ZERO
                || duty < Decimal::ZERO
            {
                return Err("Invalid spot, exchange rate or duty".into());
            }
            let (factor, divisor) = if gold {
                (Decimal::new(3212, 2), Decimal::from(100))
            } else {
                (Decimal::from(5000), Decimal::new(1555174, 4))
            };
            let base = adjusted
                .checked_mul(factor)
                .and_then(|x| x.checked_mul(fx))
                .and_then(|x| x.checked_div(divisor))
                .and_then(|x| x.checked_add(duty))
                .ok_or(overflow)?;
            (base, base.checked_mul(gst).ok_or(overflow)?)
        }
        _ => return Err("Unknown purchase method".into()),
    };
    if base <= Decimal::ZERO {
        return Err("Purchase price must be positive".into());
    }
    let units = if gold {
        kg.checked_mul(Decimal::from(100)).ok_or(overflow)?
    } else {
        kg
    };
    let bill = units.checked_mul(inclusive).ok_or(overflow)?;
    Ok(
        json!({"net_rate":base.to_string(),"inclusive_rate":inclusive.to_string(),"bill":bill.to_string()}),
    )
}

static PARTIAL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^([\w ]+) (\d+) peti ([+-]\d+)[.;] (?:sirf )?(\d+) peti (?:ka )?mcx (\d{5,6})(?: pe fixed)?, (?:baaki open|(\d+) peti khuli)$").unwrap()
});

pub fn partial_sale(text: &str) -> Option<Value> {
    let text = text
        .trim_matches([' ', '.'])
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    let m = PARTIAL.captures(&text)?;
    let party = FORMS.get(&m[1])?;
    let total = m[2].parse::<u16>().ok()?;
    let premium = m[3].parse::<i32>().ok()?;
    let fixed = m[4].parse::<u16>().ok()?;
    let rate = crate::silver::price(&m[5])?;
    if fixed == 0 || fixed >= total || total > 50 || premium.unsigned_abs() > 5000 {
        return None;
    }
    let pending = total - fixed;
    if let Some(left) = m.get(6) {
        if left.as_str().parse::<u16>().ok()? != pending {
            return None;
        }
    }
    Some(
        json!({"status":"demo_booked","kind":"PREMIUM_MCX","party":party,"peti":total,"signed_premium":premium,
        "mcx":rate,"fixed_peti":fixed,"pending_peti":pending,"customer_reply":format!("{party} ki {total} peti premium {premium:+} par book ho gayi. {fixed} peti MCX {rate} par fix, {pending} peti pending.")}),
    )
}

#[cfg(test)]
mod migration_tests {
    use super::*;
    #[test]
    fn spot_and_direct_use_workbook_units() {
        let value=price(&json!({"method":"spot","metal":"gold","kg":1,"spot":100,"adjustment":0,"fx":100,"duty":0})).unwrap();
        assert_eq!(decimal(&value, "bill").unwrap(), Decimal::from(330836));
        let value = price(
            &json!({"method":"direct","metal":"silver","kg":2,"direct":103,"gst_included":true}),
        )
        .unwrap();
        assert_eq!(decimal(&value, "net_rate").unwrap(), Decimal::from(100));
        assert!(price(&json!({"method":"direct","metal":"silver","kg":2,"direct":103})).is_err());
    }
    #[test]
    fn partial_sale_reconciles_open_quantity() {
        let v =
            partial_sale("Clearwater 3 peti +200. sirf 1 peti ka MCX 95000 pe fixed, 2 peti khuli")
                .unwrap();
        assert_eq!(v["pending_peti"], 2);
        assert!(
            partial_sale("Clearwater 3 peti +200. sirf 1 peti ka MCX 95000 pe fixed, 1 peti khuli")
                .is_none()
        );
    }
}

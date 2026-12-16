use super::*;
const EXPECTED: &str = include_str!("sales_expected.json");
pub fn sales(index: usize, o: &V, lots: &mut HashMap<usize, i64>) -> Result<String> {
    static EXPECT: std::sync::LazyLock<Vec<V>> = std::sync::LazyLock::new(|| {
        serde_json::from_str(EXPECTED).expect("valid sales comparison data")
    });
    let exp = EXPECT
        .get(index - 1)
        .context("sales run exceeds reference messages")?;
    let action = exp[0].as_str().unwrap();
    let actual = o["action"].as_str().unwrap_or_default();
    if actual.is_empty() {
        return Ok(String::new());
    }
    if actual != if action == "spot" { "book" } else { action } {
        return Ok(format!("Expected {action}, received {actual}"));
    }
    if matches!(action, "ask" | "hold") {
        return Ok("Pass".into());
    }
    if !o["party"]
        .as_str()
        .unwrap_or("")
        .to_uppercase()
        .starts_with(exp[1].as_str().unwrap())
    {
        return Ok("Incorrect party".into());
    }
    let verdict = match action {
        "balance" if o["pending"] != exp[2] => "Incorrect pending quantity",
        "balance" if lots.get(&(exp[3].as_u64().unwrap() as usize)).copied() != exp[2].as_i64() => {
            "Answer unsupported by committed deal"
        }
        "fix" => {
            let parent = exp[2].as_u64().unwrap() as usize;
            let key = o["booking"]
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| o["booking"].to_string());
            if key != parent.to_string() || o["qty"] != exp[3] || o["mcx"] != exp[4] {
                "Incorrect parent, quantity or fixing rate"
            } else if let Some(left) = lots
                .get_mut(&parent)
                .filter(|q| **q >= exp[3].as_i64().unwrap())
            {
                *left -= exp[3].as_i64().unwrap();
                "Pass"
            } else {
                "Original booking unavailable"
            }
        }
        "book" => {
            if ["qty", "premium", "mcx", "fixed", "full_price"]
                .iter()
                .enumerate()
                .any(|(i, k)| o[k] != exp[2 + i])
            {
                "Incorrect booking terms"
            } else {
                lots.insert(
                    index,
                    if exp[6].is_null() {
                        exp[2].as_i64().unwrap() - exp[5].as_i64().unwrap()
                    } else {
                        0
                    },
                );
                "Pass"
            }
        }
        "spot" => {
            let price = &o["pricing"];
            if o["qty"] != exp[2]
                || ["spot", "adjustment", "fx", "duty"]
                    .iter()
                    .enumerate()
                    .any(|(i, k)| price["terms"][k].as_f64() != exp[3 + i].as_f64())
            {
                "Incorrect spot terms"
            } else if price["side"] != "sale"
                || price["metal"] != "silver"
                || price["kg"].as_f64() != Some(30. * exp[2].as_f64().unwrap())
            {
                "Incorrect spot weight or unit"
            } else {
                lots.insert(index, 0);
                "Pass"
            }
        }
        _ => "Pass",
    };
    Ok(verdict.into())
}

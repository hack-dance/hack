//! Display documents preserve the user's key order. Do not change serde_json's map
//! feature globally: runtime stores also use it to compute canonical digests.
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

#[derive(Debug, Deserialize, Serialize)]
#[serde(untagged)]
pub enum Item {
    Null,
    Bool(bool),
    Number(serde_json::Number),
    Text(String),
    List(Vec<Item>),
    Object(IndexMap<String, Item>),
}

impl Item {
    pub fn at(&self, key: &str) -> Option<&Item> {
        match self {
            Self::Object(map) => map.get(key),
            _ => None,
        }
    }

    // JSON.stringify enumerates integer keys first and writes -0 and 1.0
    // as 0 and 1. Leave values requiring an imprecise conversion to the
    // compatibility reader. Never truncate a config value for display.
    pub fn normalize(&mut self) -> Option<()> {
        self.prepare(true)
    }

    /// Listings are already dispatched, so keep numbers that the config
    /// reader would need to pass on to its compatibility helper.
    pub fn order_keys(&mut self) {
        let _ = self.prepare(false);
    }

    fn prepare(&mut self, exact: bool) -> Option<()> {
        match self {
            Self::Number(n) => {
                let v = n.as_f64()?;
                if v.abs() > 9_007_199_254_740_991.0 || v.fract() != 0.0 {
                    return (!exact).then_some(());
                }
                *n = (v as i64).into();
            }
            Self::List(items) => {
                for value in items {
                    value.prepare(exact)?;
                }
            }
            Self::Object(map) => {
                super::object_order(map);
                for item in map.values_mut() {
                    item.prepare(exact)?;
                }
            }
            _ => {}
        }
        Some(())
    }
}

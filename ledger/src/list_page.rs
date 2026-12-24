//! A list read one page at a time in the database: what every paged list
//! contract takes and answers, so a screen and AI Connect search and walk a
//! list the same way. Newest first unless asked otherwise.
//!
//! Use this for any list of records that grows with a company's work, never a
//! cursor read into memory with a row cap: a cap hides records from search.
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// What a person or an agent asks of a list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListRequest {
    pub search: String,
    /// One of the list's sort keys; blank is its number, the order recorded.
    pub sort: String,
    pub ascending: bool,
    /// From 1. Past the last page answers the last one.
    pub page: i64,
    /// 1 to 100.
    pub page_size: i64,
}

impl Default for ListRequest {
    fn default() -> Self {
        Self {
            search: String::new(),
            sort: String::new(),
            ascending: false,
            page: 1,
            page_size: 100,
        }
    }
}

impl ListRequest {
    /// The fields of a list contract's input, as `schema` describes them.
    pub fn read(input: &Value) -> Self {
        let first = Self::default();
        Self {
            search: input["search"].as_str().unwrap_or("").trim().to_owned(),
            sort: input["sort"].as_str().unwrap_or("").to_owned(),
            ascending: input["direction"] == "asc",
            page: input["page"].as_i64().unwrap_or(first.page),
            page_size: input["page_size"].as_i64().unwrap_or(first.page_size),
        }
    }

    /// The input properties of a list sorted by `sorts`, its number first.
    pub fn schema(sorts: &[&str]) -> Value {
        json!({
            "search": {"type": "string", "maxLength": 255, "description": "Matches anywhere, ignoring case, across every record."},
            "sort": {"type": "string", "enum": sorts},
            "direction": {"type": "string", "enum": ["asc", "desc"], "description": "desc, newest or largest first, unless asked."},
            "page": {"type": "integer", "minimum": 1},
            "page_size": {"type": "integer", "minimum": 1, "maximum": 100}
        })
    }

    pub fn valid(&self) -> bool {
        self.page >= 1 && (1..=100).contains(&self.page_size) && self.search.chars().count() <= 255
    }

    /// The page to answer out of `total` records, and how many to skip.
    pub fn window(&self, total: i64) -> (i64, i64) {
        let last = ((total + self.page_size - 1) / self.page_size).max(1);
        let page = self.page.min(last);
        (page, (page - 1) * self.page_size)
    }

    /// The SQL `ORDER BY` of the asked sort: each of `orders` is a sort key
    /// with its column, and `id` breaks every tie the same way round. `None`
    /// for a key the list does not sort by.
    pub fn order_by(&self, orders: &[(&str, &str)], id: &str) -> Option<String> {
        let way = if self.ascending { "ASC" } else { "DESC" };
        let (_, column) = if self.sort.is_empty() {
            orders.first()?
        } else {
            orders.iter().find(|(key, _)| *key == self.sort)?
        };
        Some(if *column == id {
            format!("{id} {way}")
        } else {
            format!("{column} {way},{id} {way}")
        })
    }
}

/// One page of a list, and how many records match on every page.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ListPage<T> {
    pub records: Vec<T>,
    pub total: i64,
    pub page: i64,
    pub page_size: i64,
}

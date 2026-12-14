#[derive(Clone, Debug)]
pub enum Op {
    Is,
    Not,
    Has,
    Over,
    Under,
}

#[derive(Clone, Debug)]
pub struct Filter {
    pub field: String,
    pub op: Op,
    pub value: String,
}

pub fn parse(text: &str) -> Result<Filter, String> {
    for (token, op) in [("!=", Op::Not), ("~", Op::Has), (">", Op::Over), ("<", Op::Under), ("=", Op::Is)] {
        if let Some((field, value)) = text.split_once(token) {
            return Ok(Filter { field: field.trim().to_owned(), op, value: value.trim().to_owned() });
        }
    }
    Err(format!("--where {text}: expected field=value, field!=value, field~text, field>number or field<number"))
}

pub fn holds(filters: &[Filter], get: &dyn Fn(&str) -> Option<String>) -> Result<bool, String> {
    for filter in filters {
        let Some(value) = get(&filter.field) else {
            return Err(format!("--where {}: no field by that name here", filter.field));
        };
        let number = |text: &str| text.parse::<f64>().ok();
        let kept = match filter.op {
            Op::Is => value.eq_ignore_ascii_case(&filter.value),
            Op::Not => !value.eq_ignore_ascii_case(&filter.value),
            Op::Has => value.to_ascii_lowercase().contains(&filter.value.to_ascii_lowercase()),
            Op::Over => number(&value).zip(number(&filter.value)).is_some_and(|(a, b)| a > b),
            Op::Under => number(&value).zip(number(&filter.value)).is_some_and(|(a, b)| a < b),
        };
        if !kept {
            return Ok(false);
        }
    }
    Ok(true)
}

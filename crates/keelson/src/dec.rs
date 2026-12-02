//! Exact decimals for moving money: `1020.00` stays exactly 1020, and a value
//! a JSON number cannot hold exactly is refused rather than rounded.
use serde_json::Value;

/// A decimal as a whole number of units at `scale` places: 10.50 = (1050, 2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Dec {
    pub units: i128,
    pub scale: u32,
}

impl Dec {
    pub const ZERO: Dec = Dec { units: 0, scale: 0 };

    /// `-12.340`, `+5`, `.5`, `7.`; no exponent, no thousands separators.
    pub fn parse(s: &str) -> Option<Dec> {
        let s = s.trim();
        let (neg, body) = match s.strip_prefix('-') {
            Some(b) => (true, b),
            None => (false, s.strip_prefix('+').unwrap_or(s)),
        };
        let (ip, fp) = body.split_once('.').unwrap_or((body, ""));
        if (ip.is_empty() && fp.is_empty()) || !ip.bytes().all(|c| c.is_ascii_digit()) || !fp.bytes().all(|c| c.is_ascii_digit()) || fp.len() > 30 {
            return None;
        }
        let digits = format!("{}{}", ip, fp);
        let digits = digits.trim_start_matches('0');
        if digits.len() > 36 {
            return None;
        }
        let units: i128 = if digits.is_empty() { 0 } else { digits.parse().ok()? };
        Some(Dec { units: if neg { -units } else { units }, scale: fp.len() as u32 }.trimmed())
    }

    /// A JSON number (or numeric text) as a decimal; an f64 by its shortest
    /// form, which is how it was written.
    pub fn of_json(v: &Value) -> Option<Dec> {
        match v {
            Value::Number(n) => n.as_i64().map(|i| Dec { units: i as i128, scale: 0 }).or_else(|| n.as_f64().and_then(Dec::of_f64)),
            Value::String(s) => Dec::parse(s),
            _ => None,
        }
    }

    pub fn of_f64(f: f64) -> Option<Dec> {
        if !f.is_finite() {
            return None;
        }
        Dec::parse(&format!("{}", f))
    }

    /// The same value with no trailing zeros after the point.
    pub fn trimmed(mut self) -> Dec {
        while self.scale > 0 && self.units % 10 == 0 {
            self.units /= 10;
            self.scale -= 1;
        }
        self
    }

    fn at(self, scale: u32) -> Option<i128> {
        self.units.checked_mul(10i128.checked_pow(scale - self.scale)?)
    }

    pub fn add(self, o: Dec) -> Option<Dec> {
        let s = self.scale.max(o.scale);
        Some(Dec { units: self.at(s)?.checked_add(o.at(s)?)?, scale: s }.trimmed())
    }

    /// This value divided by 10^n (cents to a currency unit: n = 2).
    pub fn shift(self, n: u32) -> Dec {
        Dec { units: self.units, scale: self.scale + n }.trimmed()
    }

    /// The shortest exact text: `1020`, `0.1`, `-3.25`.
    pub fn text(self) -> String {
        let d = self.trimmed();
        let neg = d.units < 0;
        let digits = d.units.unsigned_abs().to_string();
        let s = if d.scale == 0 {
            digits
        } else {
            let pad = format!("{:0>width$}", digits, width = d.scale as usize + 1);
            let (i, f) = pad.split_at(pad.len() - d.scale as usize);
            format!("{}.{}", i, f)
        };
        if neg { format!("-{}", s) } else { s }
    }

    /// As a JSON number, only when that number is exactly this value (a whole
    /// number up to 2^63, or a fraction whose shortest f64 form gives back the
    /// same digits: about 15 significant digits).
    pub fn to_json(self) -> Result<Value, String> {
        let d = self.trimmed();
        if d.scale == 0 {
            if let Ok(i) = i64::try_from(d.units) {
                return Ok(Value::from(i));
            }
        }
        let text = d.text();
        let f: f64 = text.parse().map_err(|_| format!("{} is not a number", text))?;
        match Dec::of_f64(f) {
            Some(back) if back == d => Ok(serde_json::Number::from_f64(f).map(Value::Number).unwrap_or(Value::Null)),
            _ => Err(format!("{} has more digits than a number field holds exactly", text)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn decimals_stay_exact_or_are_refused() {
        assert_eq!(Dec::parse("1020.00").unwrap().to_json().unwrap(), json!(1020));
        assert_eq!(Dec::parse("1150.05").unwrap().to_json().unwrap(), json!(1150.05));
        assert_eq!(Dec::parse("-0.10").unwrap().text(), "-0.1");
        assert_eq!(Dec::parse(".5").unwrap().text(), "0.5");
        assert_eq!(Dec::parse("12345").unwrap().shift(2).text(), "123.45");
        assert!(Dec::parse("1e5").is_none() && Dec::parse("1,000").is_none() && Dec::parse("").is_none());
        assert!(Dec::parse("1234567890.123456789").unwrap().to_json().is_err(), "too many digits for a JSON number");
        let sum = Dec::parse("0.1").unwrap().add(Dec::parse("0.2").unwrap()).unwrap();
        assert_eq!(sum.text(), "0.3", "no floating point in sums");
        assert_eq!(Dec::of_json(&json!(0.1)).unwrap().text(), "0.1");
        assert_eq!(Dec::parse("100.50").unwrap(), Dec::parse("100.5").unwrap());
    }
}

//! Ticket estimates, as in Linear: a whole number on the ticket, offered from the team's scale
//! (`issueEstimationType`). A t-shirt scale shows its sizes as Linear does (XS 1, S 2, M 3, L 5,
//! XL 8); a local ticket takes any whole number.

use serde::{Deserialize, Serialize};

/// How a team counts estimates: Linear's `issueEstimationType`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum EstimateKind {
    /// The team doesn't estimate (until its scale is known).
    #[default]
    NotUsed,
    Exponential,
    Fibonacci,
    Linear,
    TShirt,
}

/// A team's estimate scale.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EstimateScale {
    #[serde(default)]
    pub kind: EstimateKind,
    /// Linear's `issueEstimationExtended`: two more values.
    #[serde(default)]
    pub extended: bool,
    /// Linear's `issueEstimationAllowZero`.
    #[serde(default)]
    pub allow_zero: bool,
}

const T_SHIRT: [(u32, &str); 7] = [(1, "XS"), (2, "S"), (3, "M"), (5, "L"), (8, "XL"), (13, "XXL"), (21, "XXXL")];

impl EstimateScale {
    /// What a local ticket offers: Fibonacci up to 21. Any whole number is accepted there.
    pub fn plain() -> Self {
        Self { kind: EstimateKind::Fibonacci, extended: true, allow_zero: false }
    }

    /// Whether tickets of the team have estimates at all.
    pub fn is_used(&self) -> bool {
        self.kind != EstimateKind::NotUsed
    }

    /// What the scale offers, lowest first, as `(value, label)`.
    pub fn values(&self) -> Vec<(u32, String)> {
        let more = if self.extended { 2 } else { 0 };
        let numbers: Vec<u32> = match self.kind {
            EstimateKind::NotUsed => Vec::new(),
            EstimateKind::Exponential => [1, 2, 4, 8, 16, 32, 64][..5 + more].to_vec(),
            EstimateKind::Fibonacci => [1, 2, 3, 5, 8, 13, 21][..5 + more].to_vec(),
            EstimateKind::Linear => (1..=5 + u32::try_from(more).unwrap_or(0)).collect(),
            EstimateKind::TShirt => T_SHIRT[..5 + more].iter().map(|(value, _)| *value).collect(),
        };
        let zero = (self.is_used() && self.allow_zero).then_some(0);
        zero.into_iter().chain(numbers).map(|value| (value, self.label(value))).collect()
    }

    /// How a value is shown: `S` on a t-shirt scale, the number elsewhere.
    pub fn label(&self, value: u32) -> String {
        if self.kind == EstimateKind::TShirt
            && let Some((_, label)) = T_SHIRT.iter().find(|(number, _)| *number == value)
        {
            return (*label).to_owned();
        }
        value.to_string()
    }

    /// The value a word names: a number, or a size's label in any case.
    pub fn parse(&self, text: &str) -> Option<u32> {
        let text = text.trim();
        if let Ok(value) = text.parse::<u32>() {
            return Some(value);
        }
        if self.kind == EstimateKind::TShirt {
            return T_SHIRT.iter().find(|(_, label)| label.eq_ignore_ascii_case(text)).map(|(value, _)| *value);
        }
        None
    }

    /// Whether `value` is one of the scale's.
    pub fn accepts(&self, value: u32) -> bool {
        self.values().iter().any(|(offered, _)| *offered == value)
    }

    /// The scale in words, for a refusal: `t-shirt sizes: XS (1), S (2), M (3)`.
    pub fn describe(&self) -> String {
        let kind = match self.kind {
            EstimateKind::NotUsed => return "not used".into(),
            EstimateKind::Exponential => "exponential",
            EstimateKind::Fibonacci => "Fibonacci",
            EstimateKind::Linear => "linear",
            EstimateKind::TShirt => "t-shirt sizes",
        };
        let values: Vec<String> = self
            .values()
            .into_iter()
            .map(|(value, label)| if label == value.to_string() { label } else { format!("{label} ({value})") })
            .collect();
        format!("{kind}: {}", values.join(", "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scale(kind: EstimateKind, extended: bool, allow_zero: bool) -> EstimateScale {
        EstimateScale { kind, extended, allow_zero }
    }

    #[test]
    fn t_shirt_sizes_map_as_linear_shows_them() {
        let scale = scale(EstimateKind::TShirt, false, false);
        let shown: Vec<String> = scale.values().into_iter().map(|(value, label)| format!("{label} {value}")).collect();
        assert_eq!(shown, ["XS 1", "S 2", "M 3", "L 5", "XL 8"]);
        assert_eq!(scale.label(2), "S");
        assert_eq!(scale.parse("xl"), Some(8));
        assert_eq!(scale.parse("3"), Some(3));
        assert_eq!(scale.parse("huge"), None);
        assert!(!scale.accepts(13));
        assert!(self::scale(EstimateKind::TShirt, true, false).accepts(13));
        assert_eq!(scale.describe(), "t-shirt sizes: XS (1), S (2), M (3), L (5), XL (8)");
    }

    #[test]
    fn numeric_scales_and_zero() {
        let values = |scale: EstimateScale| scale.values().into_iter().map(|(value, _)| value).collect::<Vec<_>>();
        assert_eq!(values(scale(EstimateKind::Exponential, false, false)), [1, 2, 4, 8, 16]);
        assert_eq!(values(scale(EstimateKind::Exponential, true, false)), [1, 2, 4, 8, 16, 32, 64]);
        assert_eq!(values(scale(EstimateKind::Fibonacci, false, true)), [0, 1, 2, 3, 5, 8]);
        assert_eq!(values(scale(EstimateKind::Linear, true, false)), [1, 2, 3, 4, 5, 6, 7]);
        assert_eq!(values(EstimateScale::plain()), [1, 2, 3, 5, 8, 13, 21]);
        assert_eq!(scale(EstimateKind::Linear, false, false).label(3), "3");
        assert_eq!(values(scale(EstimateKind::NotUsed, true, true)), Vec::<u32>::new());
        assert!(!scale(EstimateKind::NotUsed, false, false).is_used());
    }

    #[test]
    fn reads_linears_names() {
        let scale: EstimateScale = serde_json::from_str(r#"{"kind":"tShirt","extended":true}"#).unwrap();
        assert_eq!(scale.kind, EstimateKind::TShirt);
        assert_eq!(serde_json::to_string(&EstimateKind::NotUsed).unwrap(), "\"notUsed\"");
    }
}

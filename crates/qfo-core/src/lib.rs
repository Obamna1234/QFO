//! QFO core: the ordered file list and the logic that keeps that order on the
//! destination. Milestone 1 is a scaffold; real logic arrives in later milestones.

/// How QFO makes a destination show files in the order the user chose.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OrderMethod {
    /// Copy files one at a time, in order.
    SequentialWrites,
    /// Set increasing modified times on the copied files.
    SequentialTimestamps,
    /// Prefix each file name with its position, such as `001 - `.
    NumberedPrefix,
}

/// The zero-padded position prefix for item `position` (1-based) in a list of
/// `total` items, padded to at least two digits: `numbered_prefix(3, 120)` is `"003"`.
pub fn numbered_prefix(position: usize, total: usize) -> String {
    let width = total.max(position).to_string().len().max(2);
    format!("{position:0width$}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefix_is_padded_to_the_list_size() {
        assert_eq!(numbered_prefix(1, 9), "01");
        assert_eq!(numbered_prefix(3, 120), "003");
        assert_eq!(numbered_prefix(1000, 1000), "1000");
        assert_eq!(numbered_prefix(12, 5), "12");
    }

    #[test]
    fn prefixes_sort_in_list_order() {
        let total = 150;
        let prefixes: Vec<String> = (1..=total).map(|i| numbered_prefix(i, total)).collect();
        let mut sorted = prefixes.clone();
        sorted.sort();
        assert_eq!(prefixes, sorted);
    }

    #[test]
    fn order_methods_are_distinct() {
        assert_ne!(OrderMethod::SequentialWrites, OrderMethod::NumberedPrefix);
        assert_ne!(
            OrderMethod::SequentialTimestamps,
            OrderMethod::NumberedPrefix
        );
    }
}

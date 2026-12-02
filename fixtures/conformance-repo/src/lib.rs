pub fn add(a: i64, b: i64) -> i64 {
    a + b
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inv_0001_adds_two_numbers() {
        assert_eq!(add(2, 3), 5);
    }
}

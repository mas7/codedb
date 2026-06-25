use std::time::Duration;

/// A network client.
pub struct Client {
    pub timeout: Duration,
}

impl Client {
    pub fn connect(&self) -> bool {
        decode()
    }
}

fn decode() -> bool {
    true
}

#[cfg(test)]
mod tests {
    #[test]
    fn t() {
        assert!(super::decode());
    }
}

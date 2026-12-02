pub fn first_byte(bytes: &[u8]) -> u8 {
    bytes[0]
}

pub fn alias(value: &u8) -> u8 {
    unsafe { *std::mem::transmute::<&u8, *const u8>(value) }
}

pub fn parse(value: &str) -> u32 {
    value.parse().unwrap()
}

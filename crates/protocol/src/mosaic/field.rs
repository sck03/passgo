//! GF(256) with the same primitive polynomial as the Mosaic wire codec.
const fn tables() -> ([u8; 512], [u8; 256]) {
    let mut exp = [0; 512];
    let mut log = [0; 256];
    let mut value = 1u16;
    let mut index = 0;
    while index < 255 {
        exp[index] = value as u8;
        log[value as usize] = index as u8;
        value <<= 1;
        if value & 0x100 != 0 {
            value ^= 0x11d;
        }
        index += 1;
    }
    while index < exp.len() {
        exp[index] = exp[index - 255];
        index += 1;
    }
    (exp, log)
}
const TABLES: ([u8; 512], [u8; 256]) = tables();

pub(super) const fn multiply(a: u8, b: u8) -> u8 {
    if a == 0 || b == 0 {
        return 0;
    }
    TABLES.0[TABLES.1[a as usize] as usize + TABLES.1[b as usize] as usize]
}
// The weighted row only uses coefficients 1..=SOURCES. One read per byte,
// and no multiplication or table lookup for the XOR row.
static COEFFICIENTS: [[u8; 256]; super::SOURCES] = {
    let mut products = [[0; 256]; super::SOURCES];
    let mut index = 0;
    while index < super::SOURCES {
        let mut value = 0;
        while value < 256 {
            products[index][value] = multiply(value as u8, (index + 1) as u8);
            value += 1;
        }
        index += 1;
    }
    products
};

pub(super) fn accumulate(output: &mut [u8], input: &[u8], index: usize) {
    let targets = output[..input.len()].iter_mut().zip(input);
    if index == 0 {
        for (out, byte) in targets {
            *out ^= *byte;
        }
    } else {
        let products = &COEFFICIENTS[index];
        for (out, byte) in targets {
            *out ^= products[*byte as usize];
        }
    }
}
pub(super) fn inverse(value: u8) -> u8 {
    if value == 0 {
        return 0;
    }
    TABLES.0[255 - TABLES.1[value as usize] as usize]
}

#[cfg(test)]
mod tests {
    use super::*;
    // Independent polynomial convolution/reduction, not a lookup-table oracle.
    fn polynomial_product(a: u8, b: u8) -> u8 {
        let mut product = 0u16;
        for bit in 0..8 {
            if b & (1 << bit) != 0 {
                product ^= (a as u16) << bit;
            }
        }
        for bit in (8..16).rev() {
            if product & (1 << bit) != 0 {
                product ^= 0x11d << (bit - 8);
            }
        }
        product as u8
    }
    #[test]
    fn every_wire_coefficient_matches_polynomial_arithmetic() {
        for index in 0..super::super::SOURCES {
            let bytes: Vec<u8> = (0..=255).collect();
            let mut encoded = [0x5a; 257];
            accumulate(&mut encoded, &bytes, index);
            for &byte in &bytes {
                assert_eq!(
                    encoded[byte as usize],
                    0x5a ^ polynomial_product(byte, (index + 1) as u8)
                );
            }
            assert_eq!(encoded[256], 0x5a);
        }
        for a in 0..=u8::MAX {
            for b in 0..=u8::MAX {
                assert_eq!(multiply(a, b), polynomial_product(a, b));
            }
            if a != 0 {
                assert_eq!(multiply(a, inverse(a)), 1);
            }
        }
        assert_eq!(inverse(0), 0);
    }
}

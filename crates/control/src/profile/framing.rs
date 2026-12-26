//! Local editor sessions: bounded JSON behind a big-endian u32 length.
use std::io::{self, Read, Write};
pub fn read(reader: &mut impl Read) -> io::Result<Option<Vec<u8>>> {
    let mut header = [0; 4];
    match reader.read_exact(&mut header[..1]) {
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        result => result?,
    }
    reader.read_exact(&mut header[1..])?;
    let length = u32::from_be_bytes(header) as usize;
    if length == 0 || length > super::MAX_MESSAGE {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut bytes = vec![0; length];
    reader.read_exact(&mut bytes)?;
    Ok(Some(bytes))
}
pub fn write(writer: &mut impl Write, bytes: &[u8]) -> io::Result<()> {
    if bytes.is_empty() || bytes.len() > super::MAX_MESSAGE {
        return Err(io::ErrorKind::InvalidData.into());
    }
    writer.write_all(&(bytes.len() as u32).to_be_bytes())?;
    writer.write_all(bytes)?;
    writer.flush()
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bounds_and_truncation_are_checked_before_payload_allocation() {
        for length in [0, super::super::MAX_MESSAGE as u32 + 1] {
            assert_eq!(
                read(&mut &length.to_be_bytes()[..])
                    .expect_err("invalid length")
                    .kind(),
                io::ErrorKind::InvalidData
            );
        }
        for bytes in [&[0, 0][..], &[0, 0, 0, 2, 1][..]] {
            assert_eq!(
                read(&mut &*bytes).expect_err("truncated frame").kind(),
                io::ErrorKind::UnexpectedEof
            );
        }
        let mut wire = Vec::new();
        for bytes in [vec![1], vec![2; super::super::MAX_MESSAGE]] {
            write(&mut wire, &bytes).expect("encode");
        }
        let mut reader = &wire[..];
        assert_eq!(read(&mut reader).expect("first"), Some(vec![1]));
        assert_eq!(
            read(&mut reader).expect("second"),
            Some(vec![2; super::super::MAX_MESSAGE])
        );
        assert!(read(&mut reader).expect("clean EOF").is_none());
    }
}

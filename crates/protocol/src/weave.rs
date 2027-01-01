//! A second authenticated request binds one download direction to one live target.
use crate::{
    Error, Protocol, Result,
    wire::{Frame, Value as V},
};
pub fn bind(session: [u8; 32], attempt: [u8; 16]) -> Frame {
    Frame::new(
        Protocol::Weave,
        "BIND",
        vec![
            V::U(crate::WIRE_VERSION),
            V::B(session.to_vec().into()),
            V::B(attempt.to_vec().into()),
        ],
    )
}
pub fn attempt(frame: &Frame) -> Result<[u8; 16]> {
    if frame.protocol != Protocol::Weave
        || frame.op != "BIND"
        || frame.uint(0)? != crate::WIRE_VERSION
    {
        return Err(Error::Protocol);
    }
    frame
        .data(2)?
        .as_ref()
        .try_into()
        .map_err(|_| Error::Protocol)
}
pub fn bound(attempt: [u8; 16]) -> Frame {
    Frame::new(
        Protocol::Weave,
        "BOUND",
        vec![V::U(crate::WIRE_VERSION), V::B(attempt.to_vec().into())],
    )
}
pub fn validate_bound(frame: &Frame, attempt: [u8; 16]) -> Result<()> {
    if frame.protocol != Protocol::Weave
        || frame.op != "BOUND"
        || frame.uint(0)? != crate::WIRE_VERSION
        || frame.data(1)?.as_ref() != attempt
    {
        return Err(Error::Protocol);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bind_has_no_target_and_replies_are_bound_to_the_attempt() {
        let request = bind([3; 32], [7; 16]);
        assert_eq!(self::attempt(&request).expect("attempt"), [7; 16]);
        assert!(validate_bound(&bound([8; 16]), [7; 16]).is_err());
        let encoded = request.record().expect("record");
        assert!(encoded.len() < 80);
        let mut bad = request.clone();
        bad.fields[2] = V::B(vec![0; 15].into());
        assert!(self::attempt(&bad).is_err());
    }
}

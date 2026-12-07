//! PAN-529 vectors from WSJT-X packjt77.f90 at 6b6d74cad872b59f7e1b01ab4ed655bfa420a394.
//! Rows with a single bracketed compound call and a grid or report also
//! match vendored ft8_lib's payload encoder. Type 4 bracket handling follows
//! the Fortran layout.
use pancetta_ft8::{ft8_lib_ffi, Ft8Encoder};
use std::ffi::{c_char, CStr};

unsafe extern "C" fn lookup_dx(kind: i32, hash: u32, out: *mut c_char) -> bool {
    // The lookup is deliberately restricted to the DX's own call. Its hash
    // comes from the pinned first callsign field in the opening payload.
    if kind != 0 || hash != 0x0d3f3 {
        return false;
    }
    let bytes = b"VP2V/WE9G\0";
    // SAFETY: ft8_lib passes a writable 12-byte callsign buffer, and the
    // NUL-terminated literal fits without overlapping it.
    unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr().cast(), out, bytes.len()) };
    true
}
unsafe extern "C" fn save_hash(_call: *const c_char, _hash: u32) {}

fn c_decode_with_dx(payload: [u8; 10]) -> String {
    let msg = ft8_lib_ffi::ftx_message_t { payload, hash: 0 };
    let mut hash_if = ft8_lib_ffi::ftx_callsign_hash_interface_t {
        lookup_hash: Some(lookup_dx),
        save_hash: Some(save_hash),
    };
    let mut text = [0u8; 35];
    let mut offsets = ft8_lib_ffi::ftx_message_offsets_t {
        types: [0; 3],
        offsets: [0; 3],
    };
    // SAFETY: the decoder receives live C-layout values and a writable
    // 35-byte output buffer. Both callbacks are valid for the call.
    let result = unsafe {
        ft8_lib_ffi::ftx_message_decode(&msg, &mut hash_if, text.as_mut_ptr().cast(), &mut offsets)
    };
    assert_eq!(result as i32, 0);
    CStr::from_bytes_until_nul(&text)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string()
}

fn vectors() -> Vec<(&'static str, u8, [u8; 10])> {
    include_str!("fixtures/compound_callsign_wire.tsv")
        .lines()
        .skip(1)
        .map(|line| {
            let mut fields = line.split('\t');
            let text = fields.next().unwrap();
            let i3 = fields.next().unwrap().parse().unwrap();
            let hex = fields.next().unwrap();
            let mut payload = [0; 10];
            for (i, byte) in payload.iter_mut().enumerate() {
                *byte = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).unwrap();
            }
            (text, i3, payload)
        })
        .collect()
}

#[test]
fn compound_opening_exposes_our_call_and_grid() {
    let (text, _, payload) = vectors()[1];
    let mut reference = [0; 79];
    // SAFETY: the C encoder borrows a 10-byte payload and 79-byte output.
    unsafe { ft8_lib_ffi::ft8_encode(payload.as_ptr(), reference.as_mut_ptr()) };
    let mut encoder = Ft8Encoder::new();
    assert_eq!(encoder.encode_message(text, None).unwrap(), reference);
    assert_eq!(
        ft8_lib_ffi::ft8lib_decode_payload(&payload).as_deref(),
        Some("<...> W5AU EM10")
    );
    assert_eq!(c_decode_with_dx(payload), "<VP2V/WE9G> W5AU EM10");
}

#[test]
fn compound_exchange_matches_packjt77() {
    let mut encoder = Ft8Encoder::new();
    for (text, _, payload) in vectors() {
        let mut reference = [0; 79];
        // SAFETY: the C encoder borrows a 10-byte payload and 79-byte output.
        unsafe { ft8_lib_ffi::ft8_encode(payload.as_ptr(), reference.as_mut_ptr()) };
        assert_eq!(
            encoder.encode_message(text, None).unwrap(),
            reference,
            "{text}"
        );
    }
    assert_eq!(
        encoder.encode_message("VP2V/WE9G W5AU 73", None).unwrap(),
        encoder.encode_message("VP2V/WE9G <W5AU> 73", None).unwrap()
    );
}

#[test]
fn compound_reports_keep_reference_values() {
    let mut encoder = Ft8Encoder::new();
    for (text, _, payload) in vectors()
        .into_iter()
        .filter(|(s, _, _)| s.contains("+50") || s.contains("-50") || s.contains("-31"))
    {
        let mut reference = [0; 79];
        // SAFETY: the C encoder borrows a 10-byte payload and 79-byte output.
        unsafe { ft8_lib_ffi::ft8_encode(payload.as_ptr(), reference.as_mut_ptr()) };
        assert_eq!(
            encoder.encode_message(text, None).unwrap(),
            reference,
            "{text}"
        );
    }
}

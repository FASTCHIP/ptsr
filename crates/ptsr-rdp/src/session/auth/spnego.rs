//! Inspect only SPNEGO negotiation metadata. SSPI owns the security context
//! and verifies every token and channel binding; this module never authenticates.
use crate::credssp::Reader;

const KRB: &[u8] = b"\x2a\x86\x48\x86\xf7\x12\x01\x02\x02";
const MS_KRB: &[u8] = b"\x2a\x86\x48\x82\xf7\x12\x01\x02\x02";
const SPNEGO: &[u8] = b"\x2b\x06\x01\x05\x05\x02";

fn inner(data: &[u8], tag: u8) -> Option<&[u8]> {
    let mut r = Reader::new(data);
    let value = r.expect(tag).ok()?;
    r.is_empty().then_some(value)
}

// Both NegTokenInit.mechToken and NegTokenResp.responseToken use [2].
// Check the envelope, not the opaque Kerberos payload owned by SSPI.
fn mechanism_token(fields: &mut Reader<'_>) -> Option<()> {
    if fields.peek() != Some(0xa2) {
        return Some(());
    }
    let token = inner(fields.expect(0xa2).ok()?, 4)?;
    if token.starts_with(b"NTLMSSP\0") {
        return None;
    }
    if token.first() == Some(&0x60) {
        let gss = inner(token, 0x60)?;
        // Windows SSPI may use the Kerberos user-to-user GSS wrapper
        // (1.2.840.113554.1.2.2.3) inside an ordinary Kerberos negotiation.
        // Recognize only its envelope, never as an offered or selected SSP.
        const U2U_DER: &[u8] = b"\x06\x0a\x2a\x86\x48\x86\xf7\x12\x01\x02\x02\x03";
        if let Some(body) = gss.strip_prefix(U2U_DER) {
            match body {
                [4, 0 | 1, msg @ ..] => inner(msg, 0x30)?, // TGT-REQ / TGT-REP
                [1, 0, msg @ ..] => inner(msg, 0x6e)?,     // AP-REQ
                [2, 0, msg @ ..] => inner(msg, 0x6f)?,     // AP-REP
                _ => return None,
            };
        } else if !matches!(Reader::new(gss).expect(6).ok()?, KRB | MS_KRB) {
            return None;
        }
    }
    Some(())
}

/// The client's first token must offer Kerberos and MS-Kerberos only.
pub(super) fn offer(data: &[u8]) -> bool {
    fn mechanisms(data: &[u8]) -> Option<()> {
        let mut gss = Reader::new(inner(data, 0x60)?);
        if gss.expect(6).ok()? != SPNEGO {
            return None;
        }
        let mut init = Reader::new(inner(gss.expect(0xa0).ok()?, 0x30)?);
        let mut list = Reader::new(inner(init.expect(0xa0).ok()?, 0x30)?);
        loop {
            let oid = list.expect(6).ok()?;
            if !matches!(oid, KRB | MS_KRB) {
                return None;
            }
            if list.is_empty() {
                break;
            }
        }
        if init.peek() == Some(0xa1) {
            inner(init.expect(0xa1).ok()?, 3)?; // reqFlags
        }
        mechanism_token(&mut init)?;
        // [3] is the MIC in NegTokenInit, or hints in NegTokenInit2,
        // where the optional MIC instead uses [4].
        let mut mic = false;
        if init.peek() == Some(0xa3) {
            let field = init.expect(0xa3).ok()?;
            mic = inner(field, 4).is_some();
            if !mic {
                inner(field, 0x30)?;
            }
        }
        if !mic && init.peek() == Some(0xa4) {
            inner(init.expect(0xa4).ok()?, 4)?;
        }
        (init.is_empty() && gss.is_empty()).then_some(())
    }
    mechanisms(data).is_some()
}

/// NegTokenResp.supportedMech is mandatory on the first reply. Later responses
/// may omit it, but a reply may never switch to NTLM or another mechanism.
pub(super) fn response(data: &[u8], first: bool) -> Option<()> {
    let mut fields = Reader::new(inner(inner(data, 0xa1)?, 0x30)?);
    if fields.peek() == Some(0xa0) {
        match inner(fields.expect(0xa0).ok()?, 0x0a)? {
            [0 | 1 | 3] => (),
            _ => return None,
        }
    }
    if first || fields.peek() == Some(0xa1) {
        let oid = inner(fields.expect(0xa1).ok()?, 6)?;
        if !matches!(oid, KRB | MS_KRB) {
            return None;
        }
    }
    mechanism_token(&mut fields)?;
    if fields.peek() == Some(0xa3) {
        inner(fields.expect(0xa3).ok()?, 4)?;
    }
    fields.is_empty().then_some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn offer_with(mechs: &[&[u8]]) -> Vec<u8> {
        offer_with_fields(mechs, &[])
    }

    fn offer_with_fields(mechs: &[&[u8]], fields: &[u8]) -> Vec<u8> {
        let mut list = vec![0x30, 0];
        for oid in mechs {
            let item = [vec![6, oid.len() as u8], oid.to_vec()].concat();
            list.extend(item);
        }
        list[1] = (list.len() - 2) as u8;
        let mut init = vec![0xa0, list.len() as u8];
        init.extend_from_slice(&list);
        init.extend_from_slice(fields);
        let mut seq = vec![0x30, init.len() as u8];
        seq.extend_from_slice(&init);
        let mut mech_wrap = vec![0xa0, seq.len() as u8];
        mech_wrap.extend_from_slice(&seq);
        let mut gss_body = vec![6, SPNEGO.len() as u8];
        gss_body.extend_from_slice(SPNEGO);
        gss_body.extend_from_slice(&mech_wrap);
        let mut gss = vec![0x60, gss_body.len() as u8];
        gss.extend_from_slice(&gss_body);
        gss
    }

    #[test]
    fn offer_accepts_only_kerberos_mechanisms() {
        assert!(offer(&offer_with(&[KRB])));
        assert!(offer(&offer_with(&[KRB, MS_KRB])));
        assert!(!offer(&offer_with(&[MS_KRB, NTLM_OID])));
        assert!(!offer(&offer_with(&[NTLM_OID])));
        assert!(!offer(&offer_with(&[])));
        assert!(!offer(b"NTLMSSP\0"));
    }

    fn token_field(token: &[u8]) -> Vec<u8> {
        let mut octets = vec![4, token.len() as u8];
        octets.extend_from_slice(token);
        assert!(octets.len() < 128);
        let mut field = vec![0xa2, octets.len() as u8];
        field.extend(octets);
        field
    }

    #[test]
    fn d9_strict_offer_consumes_optional_fields_once_in_order() {
        let flags = [0xa1, 3, 3, 1, 0];
        let mic = [0xa3, 3, 4, 1, 1];
        let hints_and_mic = [0xa3, 2, 0x30, 0, 0xa4, 3, 4, 1, 1];
        let token = token_field(b"neutral!");
        let accepts = |fields: &[&[u8]]| offer(&offer_with_fields(&[KRB], &fields.concat()));
        assert!(accepts(&[&flags, &token, &mic]));
        assert!(accepts(&[&token, &hints_and_mic]));
        assert!(accepts(&[&mic]));
        assert!(accepts(&[&token, b"\xa3\x0a\x04\x08NTLMSSP\0"]));
        assert!(!accepts(&[&flags, &token_field(b"NTLMSSP\0test"), &mic]));
        assert!(!accepts(&[&token, &token]));
        assert!(!accepts(&[&mic, &token]));
        assert!(!accepts(&[&token, &[0]]));
        assert!(!accepts(&[&token[..token.len() - 1]]));
    }

    #[test]
    fn d9_strict_gss_envelope_must_identify_kerberos_in_both_directions() {
        for oid in [KRB, MS_KRB, NTLM_OID, SPNEGO] {
            let mut token = vec![0x60, (oid.len() + 3) as u8, 6, oid.len() as u8];
            token.extend_from_slice(oid);
            token.push(1); // opaque synthetic payload
            let accepted = matches!(oid, KRB | MS_KRB);
            for value in [&token[..], &token[..token.len() - 1]] {
                let expected = accepted && value.len() == token.len();
                assert_eq!(
                    offer(&offer_with_fields(&[KRB], &token_field(value))),
                    expected
                );
                let reply = response_with(None, Some(KRB), Some(value));
                assert_eq!(response(&reply, true).is_some(), expected);
            }
        }
    }

    fn response_with(state: Option<u8>, mech: Option<&[u8]>, token: Option<&[u8]>) -> Vec<u8> {
        let mut body = Vec::new();
        if let Some(state) = state {
            body.extend_from_slice(&[0xa0, 3, 0x0a, 1, state]);
        }
        if let Some(oid) = mech {
            let mut item = vec![6, oid.len() as u8];
            item.extend_from_slice(oid);
            body.push(0xa1);
            body.push(item.len() as u8);
            body.extend(item);
        }
        if let Some(token) = token {
            body.extend(token_field(token));
        }
        let mut seq = vec![0x30, body.len() as u8];
        seq.extend_from_slice(&body);
        let mut outer = vec![0xa1, seq.len() as u8];
        outer.extend_from_slice(&seq);
        outer
    }

    #[test]
    fn windows_kerberos_u2u_is_an_inner_token_not_a_negotiated_package() {
        // A synthetic GSS wrapper, not a real ticket. The Windows request
        // advertises ordinary Kerberos aliases even with a U2U mechToken.
        let u2u = b"\x2a\x86\x48\x86\xf7\x12\x01\x02\x02\x03";
        let wrap = |body: &[u8]| {
            let mut item = vec![6, u2u.len() as u8];
            item.extend_from_slice(u2u);
            item.extend_from_slice(body);
            [vec![0x60, item.len() as u8], item].concat()
        };
        let req = wrap(&[4, 0, 0x30, 0]);
        let rep = wrap(&[4, 1, 0x30, 0]);
        let field = token_field(&req);
        assert!(offer(&offer_with_fields(&[MS_KRB, KRB], &field)));
        assert!(response(&response_with(Some(1), Some(MS_KRB), Some(&rep)), true).is_some());
        assert!(response(&response_with(None, None, Some(&rep)), false).is_some());
        for bad in [&u2u[..], NTLM_OID, SPNEGO] {
            assert!(!offer(&offer_with_fields(&[MS_KRB, bad], &field)));
            assert!(response(&response_with(Some(1), Some(bad), Some(&rep)), true).is_none());
        }
        assert!(response(&response_with(Some(1), None, Some(&rep)), true).is_none());
        let ap_req = wrap(&[1, 0, 0x6e, 0]);
        let ap_rep = wrap(&[2, 0, 0x6f, 0]);
        assert!(offer(&offer_with_fields(&[KRB], &token_field(&ap_req))));
        assert!(response(&response_with(None, None, Some(&ap_rep)), false).is_some());
        for bad in [
            &req[..req.len() - 1],
            &wrap(&[]),
            &wrap(&[4, 1, 0x30, 1]),
            &wrap(&[1, 0, 0x6f, 0]),
            &wrap(b"NTLMSSP\0"),
        ] {
            assert!(!offer(&offer_with_fields(&[KRB], &token_field(bad))));
            assert!(response(&response_with(Some(1), Some(KRB), Some(bad)), true).is_none());
        }
    }

    #[test]
    fn d9_strict_response_distinguishes_marker_from_truncation() {
        let neutral = response_with(Some(1), Some(KRB), Some(b"neutral!"));
        let marker = response_with(Some(1), Some(KRB), Some(b"NTLMSSP\0"));
        assert_eq!(neutral.len(), marker.len());
        assert!(response(&neutral, true).is_some());
        assert!(response(&marker, true).is_none());
        let mut truncated = neutral;
        let length = truncated.len() - 11;
        assert_eq!(truncated[length], 10);
        truncated[length] = 8;
        assert!(response(&truncated, true).is_none());
    }

    #[test]
    fn response_requires_kerberos_selection_and_rejects_ntlm_tokens() {
        assert!(response(&response_with(Some(1), Some(KRB), None), true).is_some());
        assert!(response(&response_with(Some(0), Some(MS_KRB), None), true).is_some());
        assert!(response(&response_with(None, Some(KRB), None), true).is_some());
        // The first reply cannot omit supportedMech.
        assert!(response(&response_with(Some(1), None, None), true).is_none());
        assert!(response(&response_with(Some(1), Some(NTLM_OID), None), true).is_none());
        assert!(response(&response_with(Some(2), Some(KRB), None), true).is_none());
        assert!(response(&response_with(Some(1), Some(KRB), Some(b"NTLMSSP\0")), true).is_none());
        // Later replies may omit supportedMech but cannot change it.
        assert!(response(&response_with(None, None, None), false).is_some());
        assert!(response(&response_with(None, Some(NTLM_OID), None), false).is_none());
        assert!(response(b"invalid", true).is_none());
        assert!(response(b"NTLMSSP\0", true).is_none());
    }

    const NTLM_OID: &[u8] = b"\x2b\x06\x01\x04\x01\x82\x37\x02\x02\x0a";
}

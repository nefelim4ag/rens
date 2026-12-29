//! The readable fields of certificates (X.509) and of certificate requests (PKCS#10).
//! It does not check signatures: the panel only shows what is written.

use sha2::{Digest, Sha256};

use crate::details::decode_bytes;

/// The kinds of names in "Subject Alternative Name".
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AltNames {
    pub dns: Vec<String>,
    pub ips: Vec<String>,
    pub emails: Vec<String>,
    pub uris: Vec<String>,
}

/// Pairs such as `CN` and `example.com`, in their order.
pub type Name = Vec<(String, String)>;

#[derive(Clone, Debug, PartialEq)]
pub struct Certificate {
    pub subject: Name,
    pub issuer: Name,
    pub names: AltNames,
    pub serial: String,
    /// Seconds since the epoch.
    pub not_before: i64,
    pub not_after: i64,
    /// `RSA 2048` or `ECDSA P-256`.
    pub public_key: Option<String>,
    /// SHA-256 of the whole certificate, as openssl writes it.
    pub fingerprint: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Request {
    pub subject: Name,
    pub names: AltNames,
    /// `RSA 2048` or `ECDSA P-256`.
    pub public_key: Option<String>,
}

const SEQUENCE: u8 = 0x30;
const OID: u8 = 0x06;

/// The first element of `input`: its tag and its content. `input` moves behind it.
fn next<'a>(input: &mut &'a [u8]) -> Option<(u8, &'a [u8])> {
    let (&[tag, first], mut rest) = input.split_first_chunk::<2>()?;
    let mut length = usize::from(first);
    if first & 0x80 != 0 {
        let (bytes, after) = rest.split_at_checked(usize::from(first & 0x7f))?;
        if bytes.is_empty() || bytes.len() > 4 {
            return None;
        }
        length = bytes.iter().fold(0, |sum, b| sum << 8 | usize::from(*b));
        rest = after;
    }
    let (body, after) = rest.split_at_checked(length)?;
    *input = after;
    // No field of a certificate has a tag of two bytes.
    (tag & 0x1f != 0x1f).then_some((tag, body))
}

fn children(mut body: &[u8]) -> Option<Vec<(u8, &[u8])>> {
    let mut out = Vec::new();
    while !body.is_empty() {
        out.push(next(&mut body)?);
    }
    Some(out)
}

/// The content of the element at `ix`, when it has this tag.
fn at<'a>(list: &[(u8, &'a [u8])], ix: usize, tag: u8) -> Option<&'a [u8]> {
    list.get(ix).filter(|(t, _)| *t == tag).map(|(_, body)| *body)
}

fn oid(body: &[u8]) -> Option<String> {
    let (first, rest) = body.split_first()?;
    let arc = (first / 40).min(2);
    let mut out = format!("{arc}.{}", first - arc * 40);
    let mut value = 0u64;
    for byte in rest {
        value = value.checked_mul(128)? + u64::from(byte & 0x7f);
        if byte & 0x80 == 0 {
            out.push_str(&format!(".{value}"));
            value = 0;
        }
    }
    Some(out)
}

fn string(tag: u8, body: &[u8]) -> String {
    match tag {
        // BMPString
        0x1e => String::from_utf16_lossy(&body.as_chunks::<2>().0.iter().map(|c| u16::from_be_bytes(*c)).collect::<Vec<_>>()),
        // The other ones are UTF-8 or a part of it.
        _ => String::from_utf8_lossy(body).into_owned(),
    }
}

fn name(body: &[u8]) -> Option<Name> {
    let mut out = Vec::new();
    for (_, set) in children(body)? {
        for (_, pair) in children(set)? {
            let pair = children(pair)?;
            let id = oid(at(&pair, 0, OID)?)?;
            let short = match id.as_str() {
                "2.5.4.3" => "CN",
                "2.5.4.4" => "SN",
                "2.5.4.5" => "SERIALNUMBER",
                "2.5.4.6" => "C",
                "2.5.4.7" => "L",
                "2.5.4.8" => "ST",
                "2.5.4.9" => "STREET",
                "2.5.4.10" => "O",
                "2.5.4.11" => "OU",
                "0.9.2342.19200300.100.1.1" => "UID",
                "0.9.2342.19200300.100.1.25" => "DC",
                "1.2.840.113549.1.9.1" => "EMAILADDRESS",
                other => other,
            };
            let (tag, value) = pair.get(1)?;
            out.push((short.to_owned(), string(*tag, value)));
        }
    }
    Some(out)
}

/// `body` is a list of extensions.
fn alt_names(body: &[u8]) -> Option<AltNames> {
    let mut out = AltNames::default();
    for (_, extension) in children(body)? {
        let fields = children(extension)?;
        if oid(at(&fields, 0, OID)?)? != "2.5.29.17" {
            continue;
        }
        // `critical` can be between the id and the value.
        let mut value = fields.last()?.1;
        for (tag, name) in children(next(&mut value)?.1)? {
            match tag {
                0x81 => out.emails.push(string(0, name)),
                0x82 => out.dns.push(string(0, name)),
                0x86 => out.uris.push(string(0, name)),
                0x87 => out.ips.push(ip(name)),
                _ => {}
            }
        }
    }
    Some(out)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02X}")).collect()
}

fn ip(bytes: &[u8]) -> String {
    let four = <[u8; 4]>::try_from(bytes).map(std::net::IpAddr::from);
    four.or_else(|_| <[u8; 16]>::try_from(bytes).map(std::net::IpAddr::from)).map_or_else(|_| hex(bytes), |ip| ip.to_string())
}

/// `261227100000Z`, or the same with a year of four digits.
fn time(tag: u8, body: &[u8]) -> Option<i64> {
    let text = std::str::from_utf8(body).ok()?;
    let text = match tag {
        // UTCTime: the years 1950 to 2049.
        0x17 => format!("{}{text}", if text.get(..2)?.parse::<u32>().ok()? < 50 { "20" } else { "19" }),
        _ => text.to_owned(),
    };
    let time = jiff::civil::DateTime::strptime("%Y%m%d%H%M%SZ", text).ok()?;
    // A `Timestamp` ends before 99991231235959Z, the date of a certificate that does not expire.
    Some(time.duration_since(jiff::civil::date(1970, 1, 1).at(0, 0, 0, 0)).as_secs())
}

fn public_key(body: &[u8]) -> Option<String> {
    let fields = children(body)?;
    let algorithm = children(at(&fields, 0, SEQUENCE)?)?;
    Some(match oid(at(&algorithm, 0, OID)?)?.as_str() {
        "1.2.840.113549.1.1.1" => {
            // The first byte of a bit string counts its unused bits.
            let mut key = at(&fields, 1, 0x03)?.get(1..)?;
            let numbers = children(next(&mut key)?.1)?;
            let modulus = at(&numbers, 0, 0x02)?;
            let modulus = modulus.get(modulus.iter().position(|b| *b != 0)?..)?;
            format!("RSA {}", modulus.len() * 8 - modulus.first()?.leading_zeros() as usize)
        }
        "1.2.840.10045.2.1" => match at(&algorithm, 1, OID).and_then(oid).as_deref() {
            Some("1.2.840.10045.3.1.7") => "ECDSA P-256".into(),
            Some("1.3.132.0.34") => "ECDSA P-384".into(),
            Some("1.3.132.0.35") => "ECDSA P-521".into(),
            Some(other) => format!("ECDSA {other}"),
            None => "ECDSA".into(),
        },
        "1.3.101.112" => "Ed25519".into(),
        "1.3.101.113" => "Ed448".into(),
        other => other.into(),
    })
}

fn certificate(der: &[u8]) -> Option<Certificate> {
    let mut input = der;
    let whole = children(next(&mut input)?.1)?;
    let mut fields = children(at(&whole, 0, SEQUENCE)?)?;
    // The version is not in certificates of version 1.
    if fields.first()?.0 == 0xa0 {
        fields.remove(0);
    }
    let dates = children(at(&fields, 3, SEQUENCE)?)?;
    let date = |ix: usize| dates.get(ix).and_then(|(tag, body)| time(*tag, body));
    let extensions = fields.iter().find(|(tag, _)| *tag == 0xa3).and_then(|(_, body)| next(&mut &**body));
    let serial = at(&fields, 0, 0x02)?;
    Some(Certificate {
        serial: hex(serial.strip_prefix(&[0]).filter(|s| !s.is_empty()).unwrap_or(serial)),
        issuer: name(at(&fields, 2, SEQUENCE)?)?,
        not_before: date(0)?,
        not_after: date(1)?,
        subject: name(at(&fields, 4, SEQUENCE)?)?,
        names: extensions.and_then(|(_, body)| alt_names(body)).unwrap_or_default(),
        public_key: at(&fields, 5, SEQUENCE).and_then(public_key),
        fingerprint: Sha256::digest(der).iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(":"),
    })
}

fn read_request(der: &[u8]) -> Option<Request> {
    let mut input = der;
    let whole = children(next(&mut input)?.1)?;
    let fields = children(at(&whole, 0, SEQUENCE)?)?;
    let mut names = AltNames::default();
    for (_, attribute) in at(&fields, 3, 0xa0).and_then(children).unwrap_or_default() {
        let attribute = children(attribute)?;
        // The attribute with the extensions that the requestor wants.
        if oid(at(&attribute, 0, OID)?)? == "1.2.840.113549.1.9.14" {
            let mut set = at(&attribute, 1, 0x31)?;
            names = alt_names(next(&mut set)?.1)?;
        }
    }
    Some(Request { subject: name(at(&fields, 1, SEQUENCE)?)?, names, public_key: public_key(at(&fields, 2, SEQUENCE)?) })
}

/// The bytes of all blocks with this label.
fn blocks(pem: &str, label: &str) -> Vec<Vec<u8>> {
    let (start, end) = (format!("-----BEGIN {label}-----"), format!("-----END {label}-----"));
    let bodies = pem.split(&start).skip(1).filter_map(|rest| rest.split_once(&end));
    bodies.filter_map(|(body, _)| decode_bytes(&body.split_whitespace().collect::<String>())).collect()
}

/// The certificates in a text. Broken ones are left out.
pub fn certificates(pem: &str) -> Vec<Certificate> {
    blocks(pem, "CERTIFICATE").iter().filter_map(|der| certificate(der)).collect()
}

pub fn request(pem: &str) -> Option<Request> {
    let found = ["CERTIFICATE REQUEST", "NEW CERTIFICATE REQUEST"].iter().find_map(|label| blocks(pem, label).into_iter().next())?;
    read_request(&found)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Made with openssl for these tests. The keys were not kept.
    const CERTIFICATE: &str = include_str!("../tests/data/certificate.pem");
    const REQUEST: &str = include_str!("../tests/data/request.pem");

    #[test]
    fn reads_a_certificate() {
        let all = certificates(&format!("text\n{CERTIFICATE}-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n{CERTIFICATE}"));
        assert_eq!(all.len(), 2);
        let one = &all[0];
        let pair = |k: &str, v: &str| (k.to_owned(), v.to_owned());
        assert_eq!(one.subject, [pair("O", "Тест"), pair("CN", "example.test")]);
        assert_eq!(one.issuer, one.subject);
        assert_eq!((one.serial.as_str(), one.not_after - one.not_before), ("80AB01", 365 * 86400));
        assert_eq!(one.names.dns, ["example.test", "*.example.test"]);
        assert_eq!(one.names.ips, ["10.0.0.1", "fd00::1"]);
        assert_eq!(one.public_key.as_deref(), Some("ECDSA P-256"));
        // From `openssl x509 -fingerprint -sha256`.
        assert_eq!(one.fingerprint, "83:E4:83:4C:AD:B6:A9:3D:7A:C6:61:30:79:A7:3F:69:50:EB:9F:D4:73:28:87:4E:22:F8:42:5A:6C:48:30:96");
        assert_eq!((time(0x17, b"491231235959Z"), time(0x17, b"500101000000Z")), (Some(2_524_607_999), Some(-631_152_000)));
        assert_eq!((time(0x18, b"20500101000000Z"), time(0x17, b"x")), (Some(2_524_608_000), None));
    }

    #[test]
    fn reads_a_request() {
        let read = request(REQUEST).unwrap();
        assert_eq!(read.public_key.as_deref(), Some("RSA 2048"));
        assert_eq!((read.names.emails.as_slice(), read.names.uris.as_slice()), (["a@example.test".to_owned()].as_slice(), ["spiffe://x/y".to_owned()].as_slice()));
        assert_eq!(request("no request"), None);
    }

    #[test]
    fn reads_the_date_of_no_expiry() {
        assert_eq!(time(0x18, b"99991231235959Z"), Some(253_402_300_799));
        assert_eq!(time(0x17, b"700101000001Z"), Some(1));
    }

    #[test]
    fn broken_bytes_are_not_a_certificate() {
        let der = blocks(CERTIFICATE, "CERTIFICATE").remove(0);
        for cut in 0..der.len() {
            assert_eq!(certificate(&der[..cut]), None);
            // A wrong byte can give wrong text, but it must not stop the program.
            let mut wrong = der.clone();
            wrong[cut] ^= 0xff;
            _ = certificate(&wrong);
        }
    }
}

use anyhow::Error;
use anyhow::anyhow;
use anyhow::bail;
use debian_control::parse_identity;

/// A user identity, e.g. `John Smith <john@smi.th>`
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Identity {
    pub name: String,
    pub email: String,
}

pub fn read(from: &str) -> Result<Vec<Identity>, Error> {
    let mut remaining = from.trim();
    let mut identities = Vec::new();
    while !remaining.is_empty() {
        let (identity, rest) = remaining
            .split_once('>')
            .ok_or_else(|| anyhow!("missing '>' in identity: {:?}", remaining))?;
        if !identity.contains(" <") {
            bail!(
                "missing name or email delimiter in identity: {:?}",
                identity
            );
        }
        let complete = &remaining[..identity.len() + 1];
        let (name, email) = parse_identity(complete)?;
        identities.push(Identity {
            name: process_escapes(name)?,
            email: email.to_string(),
        });
        remaining = rest.trim_start();
        if remaining.is_empty() {
            break;
        }
        remaining = remaining
            .strip_prefix(',')
            .ok_or_else(|| anyhow!("trailing garbage in identity list: {:?}", remaining))?
            .trim_start();
    }
    Ok(identities)
}

/// Like [`read`], but tolerates values that are not `Name <email>` at all
/// (e.g. a URL, as seen in the wild for `Original-Maintainer`): such a
/// value is kept verbatim as the name with an empty email. Values that
/// attempt the identity form but are malformed still fail.
pub fn read_lenient(from: &str) -> Result<Vec<Identity>, Error> {
    match read(from) {
        Ok(identities) => Ok(identities),
        Err(error) if !from.contains('<') && !from.contains('>') => Ok(vec![Identity {
            name: from.trim().to_string(),
            email: String::new(),
        }]),
        Err(error) => Err(error),
    }
}

fn process_escapes(from: &str) -> Result<String, Error> {
    let mut bytes = from.bytes();
    let mut result = Vec::with_capacity(bytes.len());
    loop {
        match bytes.next() {
            Some(c) if b'\\' == c => match bytes.next() {
                Some(c) if [b'\'', b'"'].contains(&c) => result.push(c),
                Some(c) if b'x' == c => result.push(parse_ascii_hex(
                    bytes
                        .next()
                        .ok_or_else(|| anyhow!("\\x must be followed by a character"))?,
                    bytes
                        .next()
                        .ok_or_else(|| anyhow!("\\xX must be followed"))?,
                )?),
                Some(c) => bail!("unsupported escape: {:?}", c),
                None => bail!("\\ at end of string"),
            },
            Some(c) => result.push(c),
            None => return Ok(String::from_utf8(result)?),
        }
    }
}

fn parse_ascii_hex(first: u8, second: u8) -> Result<u8, Error> {
    // Bit ugly, but at least it doesn't involve any code
    Ok(u8::from_str_radix(
        &String::from_utf8(vec![first, second])?,
        16,
    )?)
}

#[cfg(test)]
mod tests {
    #[test]
    fn backslash() {
        use super::process_escapes;
        assert_eq!("foo", &process_escapes("foo").unwrap());
        assert_eq!("fo'o", &process_escapes("fo\\'o").unwrap());
        assert_eq!("fo'", &process_escapes("fo\\'").unwrap());
        assert!(process_escapes("fo\\").is_err());
        assert!(process_escapes("fo\\a").is_err());

        assert_eq!("a", &process_escapes("\\x61").unwrap());
    }

    #[test]
    fn read() {
        use super::Identity;
        use super::read;

        assert_eq!(
            vec![
                Identity {
                    name: "foo".to_string(),
                    email: "bar".to_string(),
                },
                Identity {
                    name: "baz".to_string(),
                    email: "quux".to_string(),
                },
            ],
            read("foo <bar>, baz <quux>").unwrap()
        );
    }

    #[test]
    fn escaped_name_and_comma() {
        let identities = super::read(r"Doe, Jo\x68n <john@example.com>,").unwrap();
        assert_eq!(1, identities.len());
        assert_eq!("Doe, John", identities[0].name);
        assert_eq!("john@example.com", identities[0].email);
        assert!(super::read("foo <bar> trailing").is_err());
        assert!(super::read("foo <bar").is_err());
    }

    #[test]
    fn read_lenient_url() {
        use super::Identity;
        use super::read_lenient;
        assert_eq!(
            vec![Identity {
                name: "https://launchpad.net/~onboard/+contactuser".to_string(),
                email: String::new(),
            }],
            read_lenient("https://launchpad.net/~onboard/+contactuser").unwrap()
        );
        assert_eq!(
            vec![Identity {
                name: "foo".to_string(),
                email: "bar".to_string(),
            }],
            read_lenient("foo <bar>").unwrap()
        );
        assert!(read_lenient("foo <bar").is_err());
    }

    #[test]
    fn lazy() {
        use super::read;
        assert!(read("just@email.com").is_err());
    }

    #[test]
    fn trailing() {
        use super::read;
        assert_eq!(1, read("foo <bar>,").unwrap().len())
    }
}

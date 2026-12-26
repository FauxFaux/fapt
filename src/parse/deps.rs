use anyhow::{Error, anyhow};
use debian_control::lossy::Relations;

use crate::rfc822;

pub fn parse_dep(multi_str: &[&str]) -> Result<Relations, Error> {
    read(&rfc822::joined(multi_str))
}

pub fn read(val: &str) -> Result<Relations, Error> {
    // Keep comma-separated groups aligned with their original text in the CLI.
    if !val.trim().is_empty() && val.split(',').any(|entry| entry.trim().is_empty()) {
        return Err(anyhow!("empty entry in dependency list: {val:?}"));
    }
    val.parse()
        .map_err(|err| anyhow!("invalid dependency list: {err}"))
}

#[cfg(test)]
mod tests {
    use super::read;
    use debian_control::relations::{BuildProfile, VersionConstraint};

    #[test]
    fn dependency_groups() {
        let deps =
            read("foo:any (>> 1:2.0~rc1) [!amd64 !i386] <!cross stage1> <stage2> | bar, baz")
                .unwrap();
        assert_eq!(2, deps.len());
        assert_eq!(2, deps[0].len());
        let foo = &deps[0][0];
        assert_eq!("foo", foo.name);
        assert_eq!(Some("any"), foo.archqual.as_deref());
        assert_eq!(
            Some((VersionConstraint::GreaterThan, "1:2.0~rc1".parse().unwrap())),
            foo.version
        );
        assert_eq!(
            Some(vec!["!amd64".to_string(), "!i386".to_string()]),
            foo.architectures
        );
        assert_eq!(
            vec![
                vec![
                    BuildProfile::Disabled("cross".into()),
                    BuildProfile::Enabled("stage1".into())
                ],
                vec![BuildProfile::Enabled("stage2".into())]
            ],
            foo.profiles
        );
        assert_eq!("bar", deps[0][1].name);
        assert_eq!("baz", deps[1][0].name);
    }

    #[test]
    fn bare_single() {
        assert_eq!("foo", read("foo").unwrap()[0][0].name);
        assert!(read("").unwrap().is_empty());
        assert!(read("foo |").is_err());
        assert!(read("foo,,bar").is_err());
        assert!(read("foo,").is_err());
        assert!(read("foo (>> 1) (<< 9)").is_err());
    }
}

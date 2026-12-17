use crate::types::*;
use neo4rs_macros::BoltStruct;

#[derive(Debug, PartialEq, Clone, BoltStruct)]
#[signature(0xB3, 0x10)]
pub struct Run {
    query: BoltString,
    parameters: BoltMap,
    extra: BoltMap,
}

impl Run {
    pub fn new(query: BoltString, parameters: BoltMap, extra: BoltMap) -> Run {
        Run {
            query,
            parameters,
            extra,
        }
    }

    /// The parameters and the extra map, given back once the message is encoded.
    pub(crate) fn into_maps(self) -> (BoltMap, BoltMap) {
        (self.parameters, self.extra)
    }
}

#[cfg(test)]
mod tests {
    use bytes::Bytes;

    use super::*;
    use crate::{messages::BoltRequest, version::Version};

    #[test]
    fn should_serialize_run() {
        let run = Run::new(
            "query".into(),
            vec![("k".into(), "v".into())].into_iter().collect(),
            vec![("db".into(), "test".into())].into_iter().collect(),
        );

        let bytes: Bytes = run.into_bytes(Version::V4_1).unwrap();

        assert_eq!(
            bytes,
            Bytes::from_static(&[
                0xB3,
                0x10,
                string::TINY | 5,
                b'q',
                b'u',
                b'e',
                b'r',
                b'y',
                map::TINY | 1,
                string::TINY | 1,
                b'k',
                string::TINY | 1,
                b'v',
                map::TINY | 1,
                string::TINY | 2,
                b'd',
                b'b',
                string::TINY | 4,
                b't',
                b'e',
                b's',
                b't',
            ])
        );
    }

    #[test]
    fn run_bytes_lends_the_maps_and_gives_them_back() {
        let mut params: BoltMap = vec![("k".into(), "v".into())].into_iter().collect();
        let mut extra: BoltMap = vec![("db".into(), "test".into())].into_iter().collect();
        let (kept_params, kept_extra) = (params.clone(), extra.clone());
        let owned = BoltRequest::run("query", kept_params.clone(), kept_extra.clone())
            .into_bytes(Version::V4_1)
            .unwrap();
        for _ in 0..2 {
            let lent =
                BoltRequest::run_bytes("query", &mut params, &mut extra, Version::V4_1).unwrap();
            assert_eq!(lent, owned);
        }
        assert_eq!((params, extra), (kept_params, kept_extra));
    }

    #[test]
    fn should_serialize_run_with_no_params() {
        let run = Run::new("query".into(), BoltMap::default(), BoltMap::default());

        let bytes: Bytes = run.into_bytes(Version::V4_1).unwrap();

        assert_eq!(
            bytes,
            Bytes::from_static(&[
                0xB3,
                0x10,
                string::TINY | 5,
                b'q',
                b'u',
                b'e',
                b'r',
                b'y',
                map::TINY,
                map::TINY,
            ])
        );
    }
}

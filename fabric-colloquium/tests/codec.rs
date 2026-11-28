use fabric_colloquium::portable::{CodecError, decode_contribution, encode_contribution};
use fabric_colloquium::{
    ActorId, Contribution, ContributionId, Kind, MAX_PARENTS, PrincipalId, TeamId,
};
use std::collections::BTreeSet;

fn record() -> Contribution {
    Contribution {
        id: ContributionId([1; 32]),
        actor: ActorId([2; 32]),
        principal: PrincipalId([3; 32]),
        team: Some(TeamId([4; 32])),
        kind: Kind::Custom {
            namespace: "n".into(),
            name: "k".into(),
        },
        parents: BTreeSet::from([ContributionId([5; 32]), ContributionId([6; 32])]),
    }
}
#[test]
fn canonical_contribution_golden_and_noncanonical_controls() {
    let mut golden = b"fabric-colloquium/contribution\0\x01".to_vec();
    golden.extend_from_slice(&[1; 32]);
    golden.extend_from_slice(&[2; 32]);
    golden.extend_from_slice(&[3; 32]);
    golden.push(1);
    golden.extend_from_slice(&[4; 32]);
    golden.push(2);
    golden.extend_from_slice(&1u16.to_be_bytes());
    golden.extend_from_slice(b"n");
    golden.extend_from_slice(&1u16.to_be_bytes());
    golden.extend_from_slice(b"k");
    golden.extend_from_slice(&2u16.to_be_bytes());
    golden.extend_from_slice(&[5; 32]);
    golden.extend_from_slice(&[6; 32]);
    assert_eq!(encode_contribution(&record()).unwrap(), golden);
    assert_eq!(decode_contribution(&golden), Ok(record()));
    let mut trailing = golden.clone();
    trailing.push(0);
    assert_eq!(decode_contribution(&trailing), Err(CodecError::Invalid));
    assert_eq!(
        decode_contribution(&golden[..golden.len() - 1]),
        Err(CodecError::Invalid)
    );
    let mut swapped = golden.clone();
    let start = swapped.len() - 64;
    swapped[start..start + 32].copy_from_slice(&[6; 32]);
    swapped[start + 32..].copy_from_slice(&[5; 32]);
    assert_eq!(decode_contribution(&swapped), Err(CodecError::Invalid));
    let mut duplicate = golden.clone();
    let start = duplicate.len() - 32;
    duplicate[start..].copy_from_slice(&[5; 32]);
    assert_eq!(decode_contribution(&duplicate), Err(CodecError::Invalid));
    let mut invalid = golden.clone();
    invalid[b"fabric-colloquium/contribution\0\x01".len() + 96] = 2;
    assert_eq!(decode_contribution(&invalid), Err(CodecError::Invalid));
    let mut too_many = record();
    too_many.parents = (0..=MAX_PARENTS)
        .map(|n| {
            let mut id = [0; 32];
            id[..8].copy_from_slice(&(n as u64).to_be_bytes());
            ContributionId(id)
        })
        .collect();
    assert_eq!(encode_contribution(&too_many), Err(CodecError::Limit));
    let mut invalid_kind = record();
    invalid_kind.kind = Kind::Custom {
        namespace: String::new(),
        name: "x".into(),
    };
    assert_eq!(encode_contribution(&invalid_kind), Err(CodecError::Invalid));
    assert_eq!(decode_contribution(&vec![0; 4096]), Err(CodecError::Limit));
}

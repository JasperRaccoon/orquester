//! `packages/api/src/auth.ts` has no TS test: the token's shape and which login answer is a challenge.
use super::*;
use serde_json::json;

#[test]
fn only_a_minted_token_has_the_shape() {
    let token = format!("orq_{}", "aZ9_-".repeat(9).get(..43).unwrap());
    assert!(is_auth_token_shape(&token));
    for other in [&token[..46], &format!("{token}\n"), &format!("x{token}"), &format!("{token}a"), ""] {
        assert!(!is_auth_token_shape(other), "{other:?}");
    }
}

#[test]
fn a_challenge_needs_its_flag_and_both_strings() {
    let challenge = AuthSecondFactorChallenge { second_factor_required: true, challenge: "c".into(), expires_at: "t".into() };
    let answer = rt::json::to_value(&AuthLoginResponse::Challenge(challenge));
    assert_eq!(answer, json!({ "secondFactorRequired": true, "challenge": "c", "expiresAt": "t" }));
    assert!(is_second_factor_challenge(&answer));
    for other in [json!(null), json!([]), json!({ "secondFactorRequired": 1, "challenge": "c", "expiresAt": "t" }), json!({ "secondFactorRequired": true, "challenge": "c" })] {
        assert!(!is_second_factor_challenge(&other), "{other}");
    }
}

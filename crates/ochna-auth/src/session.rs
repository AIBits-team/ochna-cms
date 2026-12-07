//! Pure decision logic for refresh-token rotation, separated from I/O so it can
//! be tested exhaustively.

/// What the database says about a presented refresh token.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RefreshState {
    /// `revoked_at IS NOT NULL` (revoked by logout, password change, rotation...).
    pub revoked: bool,
    /// `replaced_by IS NOT NULL`: it was already exchanged for a new token.
    pub replaced: bool,
    /// `expires_at <= now()`.
    pub expired: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefreshDecision {
    /// Exchange it for a new token and mark this one as used.
    Rotate,
    /// A spent or revoked token was presented again: the token may have been
    /// stolen. Revoke the whole family.
    ReuseDetected,
    /// Merely too old. Nothing to revoke.
    Expired,
}

/// Reuse takes precedence over expiry: presenting a spent token is suspicious
/// whether or not it has also expired meanwhile.
pub fn evaluate_refresh(state: RefreshState) -> RefreshDecision {
    if state.revoked || state.replaced {
        RefreshDecision::ReuseDetected
    } else if state.expired {
        RefreshDecision::Expired
    } else {
        RefreshDecision::Rotate
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn st(revoked: bool, replaced: bool, expired: bool) -> RefreshState {
        RefreshState {
            revoked,
            replaced,
            expired,
        }
    }

    #[test]
    fn fresh_token_rotates() {
        assert_eq!(
            evaluate_refresh(st(false, false, false)),
            RefreshDecision::Rotate
        );
    }

    #[test]
    fn expired_token_is_expired_not_reuse() {
        assert_eq!(
            evaluate_refresh(st(false, false, true)),
            RefreshDecision::Expired
        );
    }

    #[test]
    fn spent_or_revoked_tokens_trigger_reuse_detection() {
        for expired in [false, true] {
            assert_eq!(
                evaluate_refresh(st(true, false, expired)),
                RefreshDecision::ReuseDetected
            );
            assert_eq!(
                evaluate_refresh(st(false, true, expired)),
                RefreshDecision::ReuseDetected
            );
            assert_eq!(
                evaluate_refresh(st(true, true, expired)),
                RefreshDecision::ReuseDetected
            );
        }
    }
}

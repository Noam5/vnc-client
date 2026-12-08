"""Security-type selection, VeNCrypt sub-type policy, TLS trust and VNC-DES."""
import hashlib

import pytest

import security as sec

CHALLENGE = bytes(range(16))
# Pinned from asyncvnc's implementation, which is the de facto reference:
# the password is truncated to 8 bytes and each byte's bits are reversed
# before being used as a DES key.
KNOWN_ANSWERS = {
    "testpw": "7d9e197f50bd257cb12bb0b325fa508d",
    "secret": "ee22539f33a5983ec12f9c2edbc995dd",
    "longerthan8chars": "76543820b2c358fe359083c192fa77c9",
}
DER = b"a fake certificate body"
DER_SHA256 = hashlib.sha256(DER).hexdigest()


# --- security type selection -------------------------------------------------

def test_vencrypt_is_preferred_when_offered():
    # Never silently pick the unencrypted path when an encrypted one exists.
    assert sec.choose_security({sec.VNC_AUTH, sec.VENCRYPT}) == sec.VENCRYPT


def test_vnc_auth_is_preferred_over_no_auth():
    assert sec.choose_security({sec.NONE, sec.VNC_AUTH}) == sec.VNC_AUTH


def test_no_auth_is_used_when_it_is_all_there_is():
    assert sec.choose_security({sec.NONE}) == sec.NONE


def test_unsupported_security_types_are_refused():
    with pytest.raises(sec.UnsupportedSecurity) as exc:
        sec.choose_security({16, 18})
    assert "16" in str(exc.value) and "18" in str(exc.value)


# --- VeNCrypt sub-type policy ------------------------------------------------

def test_x509_is_preferred_over_anonymous_tls():
    # Anonymous TLS cannot be authenticated at all, and modern OpenSSL
    # disables the ciphers it needs.
    assert sec.choose_subtype([sec.TLS_VNC, sec.X509_VNC]) == sec.X509_VNC


def test_authenticated_subtype_is_preferred_over_unauthenticated():
    assert sec.choose_subtype([sec.X509_NONE, sec.X509_VNC]) == sec.X509_VNC


def test_anonymous_tls_is_accepted_when_it_is_all_there_is():
    assert sec.choose_subtype([sec.TLS_VNC]) == sec.TLS_VNC


def test_plain_subtype_is_refused_because_it_does_not_encrypt():
    # VeNCrypt "Plain" sends the password with no TLS at all.
    with pytest.raises(sec.UnsupportedSecurity):
        sec.choose_subtype([sec.PLAIN])


def test_subtype_says_which_inner_auth_follows_the_tunnel():
    assert sec.inner_auth(sec.X509_VNC) == sec.VNC_AUTH
    assert sec.inner_auth(sec.TLS_VNC) == sec.VNC_AUTH
    assert sec.inner_auth(sec.X509_NONE) == sec.NONE
    assert sec.inner_auth(sec.TLS_NONE) == sec.NONE


# --- TLS trust ---------------------------------------------------------------

def test_matching_fingerprint_is_trusted():
    sec.TlsPolicy(fingerprint=DER_SHA256).verify(DER)


def test_fingerprint_comparison_ignores_case_and_colons():
    noisy = ":".join(DER_SHA256[i:i + 2] for i in range(0, 64, 2)).upper()
    sec.TlsPolicy(fingerprint=noisy).verify(DER)


def test_mismatched_fingerprint_is_rejected_and_reports_what_was_seen():
    with pytest.raises(sec.TlsTrustError) as exc:
        sec.TlsPolicy(fingerprint="00" * 32).verify(DER)
    assert DER_SHA256 in str(exc.value)


def test_insecure_accepts_any_certificate():
    sec.TlsPolicy(insecure=True).verify(DER)


def test_no_trust_configured_fails_closed_but_offers_the_fingerprint():
    # Failing closed is only useful if it tells you how to proceed.
    with pytest.raises(sec.TlsTrustError) as exc:
        sec.TlsPolicy().verify(DER)
    assert DER_SHA256 in str(exc.value)
    assert "--tls-fingerprint" in str(exc.value)


def test_a_ca_file_defers_to_the_handshake_that_already_checked_it():
    sec.TlsPolicy(ca_file="/some/ca.pem").verify(DER)


def test_fingerprint_of_wrong_length_is_rejected_as_a_typo():
    with pytest.raises(ValueError):
        sec.TlsPolicy(fingerprint="abcd").verify(DER)


# --- VNC-DES challenge response ----------------------------------------------

@pytest.mark.parametrize("password, expected", KNOWN_ANSWERS.items())
def test_challenge_response_matches_the_reference_implementation(password, expected):
    assert sec.vnc_auth_response(password, CHALLENGE).hex() == expected


def test_passwords_are_truncated_to_eight_characters():
    # A protocol limitation worth having pinned: these must be identical.
    assert sec.vnc_auth_response("longerth", CHALLENGE) == sec.vnc_auth_response(
        "longerthan8chars", CHALLENGE
    )


def test_short_passwords_are_null_padded_not_rejected():
    assert len(sec.vnc_auth_response("ab", CHALLENGE)) == 16


# --- certificate description and interactive trust ---------------------------

@pytest.fixture(scope="module")
def cert():
    import rfb_test_server as srv

    certificate = srv.Certificate(common_name="described-host")
    yield certificate
    certificate.cleanup()


def test_certificate_is_described_for_display(cert):
    info = sec.describe_certificate(cert.der)
    assert info.fingerprint == cert.fingerprint
    assert "described-host" in info.subject
    assert "described-host" in info.issuer
    assert info.self_signed is True
    assert info.expired is False


def test_fingerprint_is_grouped_for_reading(cert):
    grouped = sec.describe_certificate(cert.der).grouped_fingerprint
    assert grouped.count(":") == 31
    assert grouped.replace(":", "") == cert.fingerprint


def test_prompt_is_asked_when_nothing_else_decides(cert):
    asked = []

    def prompt(info):
        asked.append(info)
        return True

    sec.TlsPolicy(prompt=prompt).verify(cert.der)
    assert len(asked) == 1
    assert asked[0].fingerprint == cert.fingerprint


def test_declining_the_prompt_refuses_the_certificate(cert):
    with pytest.raises(sec.TlsTrustError, match="declined"):
        sec.TlsPolicy(prompt=lambda info: False).verify(cert.der)


def test_prompt_is_not_asked_when_the_fingerprint_already_matches(cert):
    def prompt(info):
        raise AssertionError("should not be consulted")

    sec.TlsPolicy(fingerprint=cert.fingerprint, prompt=prompt).verify(cert.der)


def test_prompt_is_not_asked_when_running_insecure(cert):
    def prompt(info):
        raise AssertionError("should not be consulted")

    sec.TlsPolicy(insecure=True, prompt=prompt).verify(cert.der)


def test_a_known_but_changed_fingerprint_never_reaches_the_prompt(cert):
    # A host whose certificate changed is a mismatch to report, not a fresh
    # decision to re-ask; re-prompting would train the user to click through.
    def prompt(info):
        raise AssertionError("should not be consulted")

    with pytest.raises(sec.TlsTrustError, match="mismatch"):
        sec.TlsPolicy(fingerprint="00" * 32, prompt=prompt).verify(cert.der)

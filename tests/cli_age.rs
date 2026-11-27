//! CLI integration tests for initos age encryption/decryption commands.

use age::secrecy::ExposeSecret;
use std::io::{Cursor, Read, Write};
use std::path::PathBuf;
use std::process::Command;
use std::str::FromStr;
use tempfile::NamedTempFile;

fn gen_keypair() -> (String, String) {
    let identity = age::x25519::Identity::generate();
    let recipient = identity.to_public();
    (
        identity.to_string().expose_secret().to_string(),
        recipient.to_string(),
    )
}

fn encrypt_for_test(
    recipient: &str,
    plaintext: &[u8],
) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    let recip = age::x25519::Recipient::from_str(recipient)?;
    let encryptor = age::Encryptor::with_recipients(std::iter::once(&recip as &dyn age::Recipient))?;
    let mut buf = Vec::new();
    let mut w = encryptor.wrap_output(&mut buf)?;
    w.write_all(plaintext)?;
    w.finish()?;
    Ok(buf)
}

fn scrypt_encrypt_for_test(
    pass: &str,
    plaintext: &[u8],
) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    let mut recip = age::scrypt::Recipient::new(pass.to_owned().into());
    recip.set_work_factor(14);
    let encryptor = age::Encryptor::with_recipients(std::iter::once(&recip as &dyn age::Recipient))?;
    let mut buf = Vec::new();
    let mut w = encryptor.wrap_output(&mut buf)?;
    w.write_all(plaintext)?;
    w.finish()?;
    Ok(buf)
}

fn initos_binary() -> PathBuf {
    if let Ok(path) = std::env::var("INITOS_BINARY") {
        return path.into();
    }
    PathBuf::from(env!("CARGO_BIN_EXE_initos"))
}

fn decrypt_for_test(
    identity: &str,
    cipher: &[u8],
) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    let id = age::x25519::Identity::from_str(identity)?;
    let decryptor = age::Decryptor::new(Cursor::new(cipher))?;
    let mut decrypted = Vec::new();
    let mut r = decryptor.decrypt(std::iter::once(&id as &dyn age::Identity))?;
    r.read_to_end(&mut decrypted)?;
    Ok(decrypted)
}

fn age_cli_available() -> bool {
    match Command::new("age").arg("--version").output() {
        Ok(out) => {
            assert!(
                out.status.success(),
                "age --version failed: {:?}",
                String::from_utf8_lossy(&out.stderr)
            );
            true
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            eprintln!("SKIP: age CLI not found in PATH");
            false
        }
        Err(e) => panic!("failed to invoke age --version: {e}"),
    }
}

#[test]
fn test_encrypt_compatible_with_age_cli() -> Result<(), Box<dyn std::error::Error>> {
    if !age_cli_available() {
        return Ok(());
    }
    let (identity, recipient) = gen_keypair();
    let plaintext = b"test encrypt compatible";
    let encrypted = encrypt_for_test(&recipient, plaintext)?;

    let mut identity_file = NamedTempFile::new()?;
    identity_file.write_all(identity.as_bytes())?;
    identity_file.flush()?;

    let mut cipher_file = NamedTempFile::new()?;
    cipher_file.write_all(&encrypted)?;
    cipher_file.flush()?;

    let status = Command::new("age")
        .args([
            "-d",
            "-i",
            identity_file.path().to_str().unwrap(),
            "-o",
            "/dev/null",
            cipher_file.path().to_str().unwrap(),
        ])
        .spawn()?;
    let output = status.wait_with_output()?;
    assert!(
        output.status.success(),
        "age decryption failed: {:?}",
        output
    );
    Ok(())
}

#[test]
fn test_age_cli_encrypt_compatible_with_decrypt() -> Result<(), Box<dyn std::error::Error>> {
    if !age_cli_available() {
        return Ok(());
    }
    let (identity, recipient) = gen_keypair();
    let plaintext = b"test decrypt compatible";

    let mut input_file = NamedTempFile::new()?;
    input_file.write_all(plaintext)?;
    input_file.flush()?;

    let output_dir = tempfile::tempdir()?;
    let output_path = output_dir.path().join("out.age");

    let status = Command::new("age")
        .args(["-r", &recipient, "-o", output_path.to_str().unwrap()])
        .stdin(std::process::Stdio::null())
        .arg(input_file.path())
        .spawn()?;
    let result = status.wait_with_output()?;
    assert!(
        result.status.success(),
        "age encryption failed: {:?}",
        result
    );

    let encrypted = std::fs::read(&output_path)?;
    let decrypted = decrypt_for_test(&identity, &encrypted)?;
    assert_eq!(&decrypted[..], plaintext);
    Ok(())
}

#[test]
fn test_scrypt_encrypt_decrypt() -> Result<(), Box<dyn std::error::Error>> {
    let plaintext = b"test scrypt";
    let pass = "testpassphrase123";
    let encrypted = scrypt_encrypt_for_test(pass, plaintext)?;

    let identity = age::scrypt::Identity::new(pass.to_owned().into());
    let decryptor = age::Decryptor::new(Cursor::new(&encrypted))?;
    let mut decrypted = Vec::new();
    let mut r = decryptor.decrypt(std::iter::once(&identity as &dyn age::Identity))?;
    r.read_to_end(&mut decrypted)?;

    assert_eq!(&decrypted[..], plaintext);
    Ok(())
}

#[test]
fn test_scrypt_compatible_with_age_cli() -> Result<(), Box<dyn std::error::Error>> {
    if !age_cli_available() {
        return Ok(());
    }
    let pass = "testpassphrase456";
    let plaintext = b"scrypt compatible test";
    let encrypted = scrypt_encrypt_for_test(pass, plaintext)?;

    let mut cipher_file = NamedTempFile::new()?;
    cipher_file.write_all(&encrypted)?;
    cipher_file.flush()?;

    let output_path = NamedTempFile::new()?.into_temp_path();

    let cmd = format!(
        "age -d -o {} {}",
        output_path.to_str().unwrap(),
        cipher_file.path().to_str().unwrap()
    );

    let mut p = rexpect::spawn(&cmd, Some(10_000))
        .unwrap_or_else(|e| panic!("Failed to run age via rexpect: {}", e));

    p.exp_regex("Enter passphrase.*")
        .unwrap_or_else(|e| panic!("Failed to match passphrase prompt: {}", e));
    p.send_line(pass).unwrap();

    p.exp_eof()
        .unwrap_or_else(|e| panic!("Failed expecting EOF from age: {}", e));

    let decrypted = std::fs::read(&output_path)?;
    assert_eq!(&decrypted[..], plaintext);
    Ok(())
}

#[test]
fn test_decrypt_with_id_env_var() -> Result<(), Box<dyn std::error::Error>> {
    let (identity_str, recipient) = gen_keypair();
    let plaintext = b"test decrypt with ID env var";
    let encrypted = encrypt_for_test(&recipient, plaintext)?;

    let mut status = Command::new(initos_binary())
        .env("ID", &identity_str)
        .args(["decrypt"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()?;

    let mut stdin = status.stdin.take().unwrap();
    stdin.write_all(&encrypted)?;
    drop(stdin);

    let output = status.wait_with_output()?;
    assert!(
        output.status.success(),
        "initos decrypt with ID failed: {:?}",
        output
    );
    assert_eq!(&output.stdout[..], plaintext);
    Ok(())
}

#[test]
fn test_decrypt_with_raw_key_on_stdin() -> Result<(), Box<dyn std::error::Error>> {
    let (identity_str, recipient) = gen_keypair();
    let plaintext = b"test decrypt with key on stdin";
    let encrypted = encrypt_for_test(&recipient, plaintext)?;

    let mut status = Command::new(initos_binary())
        .args(["decrypt"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()?;

    let mut stdin = status.stdin.take().unwrap();
    stdin.write_all(identity_str.as_bytes())?;
    stdin.write_all(b"\n")?;
    stdin.write_all(&encrypted)?;
    drop(stdin);

    let output = status.wait_with_output()?;
    assert!(
        output.status.success(),
        "initos decrypt with key on stdin failed: {:?}",
        output
    );
    assert_eq!(&output.stdout[..], plaintext);
    Ok(())
}

#[test]
fn test_decrypt_with_key_file_env_var() -> Result<(), Box<dyn std::error::Error>> {
    let (identity_str, recipient) = gen_keypair();
    let plaintext = b"test decrypt with KEY_FILE env var";
    let encrypted = encrypt_for_test(&recipient, plaintext)?;

    let mut key_file = NamedTempFile::new()?;
    key_file.write_all(identity_str.as_bytes())?;
    key_file.flush()?;
    let key_path = key_file.path().to_owned();

    let mut cipher_file = NamedTempFile::new()?;
    cipher_file.write_all(&encrypted)?;
    cipher_file.flush()?;
    let cipher_path = cipher_file.path().to_owned();

    let status = Command::new(initos_binary())
        .env("KEY_FILE", key_path.to_string_lossy().as_ref())
        .args(["decrypt"])
        .stdin(std::process::Stdio::from(std::fs::File::open(
            &cipher_path,
        )?))
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()?;

    let output = status.wait_with_output()?;
    assert!(
        output.status.success(),
        "initos decrypt with KEY_FILE failed: {:?}",
        output
    );
    assert_eq!(&output.stdout[..], plaintext);
    Ok(())
}

#[test]
fn test_decrypt_input_file_with_env_key() -> Result<(), Box<dyn std::error::Error>> {
    let plaintext = b"decrypt input file with env key test";
    let pass = "envkeytestpassphrase";
    let encrypted = scrypt_encrypt_for_test(pass, plaintext)?;

    let mut cipher_file = NamedTempFile::new()?;
    cipher_file.write_all(&encrypted)?;
    cipher_file.flush()?;

    let status = Command::new(initos_binary())
        .env("KEY", pass)
        .args(["decrypt", cipher_file.path().to_str().unwrap()])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()?;

    let output = status.wait_with_output()?;
    assert!(
        output.status.success(),
        "initos decrypt with input file + KEY failed: {:?}",
        output
    );
    assert_eq!(&output.stdout[..], plaintext);
    Ok(())
}

#[test]
fn test_decrypt_with_flags_i_and_o() -> Result<(), Box<dyn std::error::Error>> {
    let (identity_str, recipient) = gen_keypair();
    let plaintext = b"test decrypt with -i and -o flags";
    let encrypted = encrypt_for_test(&recipient, plaintext)?;

    let mut key_file = NamedTempFile::new()?;
    key_file.write_all(identity_str.as_bytes())?;
    key_file.flush()?;

    let mut cipher_file = NamedTempFile::new()?;
    cipher_file.write_all(&encrypted)?;
    cipher_file.flush()?;

    let output_dir = tempfile::tempdir()?;
    let output_path = output_dir.path().join("out.age");

    let status = Command::new(initos_binary())
        .args([
            "decrypt",
            "-i",
            key_file.path().to_str().unwrap(),
            "-o",
            output_path.to_str().unwrap(),
            cipher_file.path().to_str().unwrap(),
        ])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()?;

    let output = status.wait_with_output()?;
    assert!(
        output.status.success(),
        "initos decrypt with -i and -o failed: {:?}",
        output
    );

    let decrypted = std::fs::read(&output_path)?;
    assert_eq!(&decrypted[..], plaintext);
    Ok(())
}

#[test]
fn test_decrypt_with_i_key_string() -> Result<(), Box<dyn std::error::Error>> {
    let (identity_str, recipient) = gen_keypair();
    let plaintext = b"test decrypt with direct -i key string";
    let encrypted = encrypt_for_test(&recipient, plaintext)?;

    let mut cipher_file = NamedTempFile::new()?;
    cipher_file.write_all(&encrypted)?;
    cipher_file.flush()?;

    let status = Command::new(initos_binary())
        .args([
            "decrypt",
            "-i",
            &identity_str,
            cipher_file.path().to_str().unwrap(),
        ])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()?;

    let output = status.wait_with_output()?;
    assert!(
        output.status.success(),
        "initos decrypt with direct key string failed: {:?}",
        output
    );
    assert_eq!(&output.stdout[..], plaintext);
    Ok(())
}

#[test]
fn test_decrypt_file_prompt_for_password() -> Result<(), Box<dyn std::error::Error>> {
    let pass = "promptpass123";
    let plaintext = b"prompt compatible test for decrypt";
    let encrypted = scrypt_encrypt_for_test(pass, plaintext)?;

    let mut cipher_file = NamedTempFile::new()?;
    cipher_file.write_all(&encrypted)?;
    cipher_file.flush()?;

    let output_dir = tempfile::tempdir()?;
    let output_path = output_dir.path().join("out.age");

    let cmd = format!(
        "{} decrypt -o {} {}",
        initos_binary().to_str().unwrap(),
        output_path.to_str().unwrap(),
        cipher_file.path().to_str().unwrap()
    );

    let mut p = rexpect::spawn(&cmd, Some(10_000))
        .unwrap_or_else(|e| panic!("Failed to run initos via rexpect: {}", e));

    p.exp_regex("Enter passphrase.*")
        .unwrap_or_else(|e| panic!("Failed to match passphrase prompt: {}", e));
    p.send_line(pass).unwrap();

    p.exp_eof()
        .unwrap_or_else(|e| panic!("Failed expecting EOF: {}", e));

    let decrypted = std::fs::read(&output_path)?;
    assert_eq!(&decrypted[..], plaintext);
    Ok(())
}

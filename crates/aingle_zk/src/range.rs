// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

//! Range proofs using Bulletproofs+.
//!
//! The optional `bulletproofs` feature uses the Tari implementation with
//! AIngle's existing Pedersen commitments. Version 1 of the public proof
//! carries a format marker. Legacy Bulletproofs records must be reissued by
//! their prover. Neither verifier nor deserializer imports private openings.
//!
//! ## Example
//!
//! ```rust
//! use aingle_zk::RangeProofGenerator;
//!
//! // Create generator for 32-bit range [0, 2^32)
//! let generator = RangeProofGenerator::new(32);
//!
//! // Prove that value 1000 is in range
//! let proof = generator.prove(1000).expect("value in range");
//!
//! // Verify the proof
//! assert!(generator.verify(&proof).unwrap());
//! ```
//!
//! This module requires the `bulletproofs` feature.

use crate::commitment::{CommitmentOpening, PedersenCommitment};
use crate::error::{Result, ZkError};
use curve25519_dalek::{
    constants::RISTRETTO_BASEPOINT_POINT, ristretto::RistrettoPoint, scalar::Scalar,
};
use rand::{rand_core::UnwrapErr, rngs::SysRng};
use serde::{Deserialize, Serialize};
use tari_bulletproofs_plus::{
    commitment_opening::CommitmentOpening as ProofOpening,
    generators::pedersen_gens::ExtensionDegree, range_parameters::RangeParameters,
    range_proof::VerifyAction, range_statement::RangeStatement, range_witness::RangeWitness,
    ristretto::RistrettoRangeProof, PedersenGens, Transcript,
};

const FORMAT: &[u8] = b"AIBP+\x01";
const DOMAIN: &[u8] = b"aingle/range/bulletproofs-plus/v1";

fn decode(bytes: &[u8]) -> Result<RistrettoRangeProof> {
    let encoded = bytes.strip_prefix(FORMAT).ok_or_else(|| {
        ZkError::InvalidProof("Unsupported range proof format, reissue with AIngle 0.10".into())
    })?;
    RistrettoRangeProof::from_bytes(encoded)
        .map_err(|_| ZkError::InvalidProof("Invalid Bulletproofs+ encoding".into()))
}

/// Range proof generators (cached for efficiency)
///
/// Generators should be created once and reused for multiple proofs
/// with the same bit range for best performance.
pub struct RangeProofGenerator {
    parameters: Option<RangeParameters<RistrettoPoint>>,
    /// Number of bits for the range [0, 2^n_bits)
    n_bits: usize,
}

impl RangeProofGenerator {
    /// Create a new range proof generator
    ///
    /// # Arguments
    /// * `n_bits` - Number of bits determining the range [0, 2^n_bits)
    ///
    /// # Performance
    /// Generator creation precomputes points, so reuse generators when possible.
    /// Creating a generator once and calling prove() multiple times is much faster
    /// than creating a new generator for each proof.
    ///
    /// # Example
    /// ```rust
    /// use aingle_zk::RangeProofGenerator;
    ///
    /// // For 8-bit values [0, 256)
    /// let gen_8bit = RangeProofGenerator::new(8);
    ///
    /// // For 32-bit values [0, 4294967296)
    /// let gen_32bit = RangeProofGenerator::new(32);
    ///
    /// // For 64-bit values [0, 2^64)
    /// let gen_64bit = RangeProofGenerator::new(64);
    /// ```
    pub fn new(n_bits: usize) -> Self {
        // The library calls the value base H and the opening base G.
        let value = RISTRETTO_BASEPOINT_POINT;
        let opening = PedersenCommitment::generator_h();
        let gens = PedersenGens {
            h_base: value,
            h_base_compressed: value.compress(),
            g_base_vec: vec![opening],
            g_base_compressed_vec: vec![opening.compress()],
            extension_degree: ExtensionDegree::DefaultPedersen,
        };
        let parameters = RangeParameters::init(n_bits, 1, gens).ok();
        Self { parameters, n_bits }
    }

    fn statement(&self, commitment: RistrettoPoint) -> Result<RangeStatement<RistrettoPoint>> {
        let parameters = self.parameters.as_ref().ok_or_else(|| {
            ZkError::InvalidInput("Range width must be a power of two up to 64".into())
        })?;
        RangeStatement::init(parameters.clone(), vec![commitment], vec![None], None)
            .map_err(|_| ZkError::InvalidProof("Invalid range statement".into()))
    }

    /// Get the number of bits this generator supports
    pub fn bit_size(&self) -> usize {
        self.n_bits
    }

    /// Get the maximum value this generator can prove (2^n_bits - 1)
    pub fn max_value(&self) -> u64 {
        if self.n_bits >= 64 {
            u64::MAX
        } else {
            (1u64 << self.n_bits) - 1
        }
    }

    /// Create a range proof for a value
    ///
    /// Proves that `value` is in range [0, 2^n_bits) without revealing it.
    ///
    /// # Arguments
    /// * `value` - The value to prove is in range (must be < 2^n_bits)
    ///
    /// # Returns
    /// A `RangeProof` that can be verified without revealing the value
    ///
    /// # Errors
    /// Returns `ZkError::InvalidRange` if value is out of range
    ///
    /// # Example
    /// ```rust
    /// use aingle_zk::RangeProofGenerator;
    ///
    /// let generator = RangeProofGenerator::new(32);
    /// let proof = generator.prove(1000).expect("value in range");
    /// assert!(generator.verify(&proof).unwrap());
    /// ```
    ///
    pub fn prove(&self, value: u64) -> Result<RangeProof> {
        self.prove_with_blinding(value, &Scalar::random(&mut UnwrapErr(SysRng)))
    }

    /// Create a proof using the opening of an existing AIngle commitment.
    pub fn prove_with_blinding(&self, value: u64, blinding: &Scalar) -> Result<RangeProof> {
        if self.n_bits < 64 && value >= 1u64 << self.n_bits {
            return Err(ZkError::InvalidRange(0, 1u64 << self.n_bits));
        }
        let commitment = PedersenCommitment::commit_with_blinding(value, blinding);
        let statement = self.statement(
            commitment
                .to_point()
                .ok_or(ZkError::CommitmentVerificationFailed)?,
        )?;
        let witness = RangeWitness::init(vec![ProofOpening::new(value, vec![*blinding])])
            .map_err(|_| ZkError::InvalidInput("Invalid range witness".into()))?;
        let proof = RistrettoRangeProof::prove(&mut Transcript::new(DOMAIN), &statement, &witness)
            .map_err(|_| ZkError::CryptoError("Range proof generation failed".into()))?;
        let mut proof_bytes = FORMAT.to_vec();
        proof_bytes.extend_from_slice(&proof.to_bytes());
        Ok(RangeProof {
            proof_bytes,
            commitment: commitment.to_bytes(),
            n_bits: self.n_bits,
            blinding: blinding.to_bytes(),
        })
    }

    /// Verify a range proof
    ///
    /// Verifies that the proof is valid for the claimed range
    /// without learning the actual value.
    ///
    /// # Arguments
    /// * `proof` - The range proof to verify
    ///
    /// # Returns
    /// `Ok(true)` if the proof is valid, `Ok(false)` if invalid
    ///
    /// # Errors
    /// Returns error if proof is malformed or bit size doesn't match
    ///
    /// # Example
    /// ```rust
    /// use aingle_zk::RangeProofGenerator;
    ///
    /// let generator = RangeProofGenerator::new(16);
    /// let proof = generator.prove(42).unwrap();
    ///
    /// // Verification succeeds
    /// assert!(generator.verify(&proof).unwrap());
    /// ```
    pub fn verify(&self, proof: &RangeProof) -> Result<bool> {
        if proof.n_bits != self.n_bits {
            return Err(ZkError::InvalidProof(format!(
                "Bit size mismatch: expected {}, got {}",
                self.n_bits, proof.n_bits
            )));
        }

        let parsed = decode(&proof.proof_bytes)?;
        let point = proof
            .to_pedersen()
            .to_point()
            .ok_or_else(|| ZkError::InvalidProof("Invalid range commitment".into()))?;
        let statement = self.statement(point)?;
        Ok(RistrettoRangeProof::verify_batch(
            &mut [Transcript::new(DOMAIN)],
            &[statement],
            &[parsed],
            VerifyAction::VerifyOnly,
        )
        .is_ok())
    }

    /// Verify each public proof in parallel, retaining the caller's order.
    pub fn verify_batch(&self, proofs: &[RangeProof]) -> Result<Vec<bool>> {
        use rayon::prelude::*;
        proofs.par_iter().map(|proof| self.verify(proof)).collect()
    }
}

/// A versioned Bulletproofs+ range proof and its public commitment.
#[derive(Clone, Serialize, Deserialize)]
pub struct RangeProof {
    /// Serialized bulletproof (inner product proof)
    pub proof_bytes: Vec<u8>,
    /// Pedersen commitment to the value (32-byte compressed point)
    pub commitment: [u8; 32],
    /// Number of bits determining the range [0, 2^n_bits)
    pub n_bits: usize,
    /// Private opening retained by the prover. Public records omit it.
    #[serde(skip)]
    pub blinding: [u8; 32],
}

impl std::fmt::Debug for RangeProof {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RangeProof")
            .field("commitment", &self.commitment)
            .field("n_bits", &self.n_bits)
            .finish_non_exhaustive()
    }
}

impl RangeProof {
    /// Get the range [0, max) that this proof covers
    ///
    /// # Example
    /// ```rust
    /// use aingle_zk::RangeProofGenerator;
    ///
    /// let generator = RangeProofGenerator::new(8);
    /// let proof = generator.prove(100).unwrap();
    ///
    /// let (min, max) = proof.range();
    /// assert_eq!(min, 0);
    /// assert_eq!(max, 256); // 2^8
    /// ```
    pub fn range(&self) -> (u64, u64) {
        let max = if self.n_bits >= 64 {
            u64::MAX
        } else {
            1u64 << self.n_bits
        };
        (0, max)
    }

    /// Get the commitment bytes
    pub fn commitment(&self) -> &[u8; 32] {
        &self.commitment
    }

    /// Convert to Pedersen commitment
    ///
    /// Returns the commitment as a `PedersenCommitment` for use
    /// with other ZK operations.
    pub fn to_pedersen(&self) -> PedersenCommitment {
        PedersenCommitment::from_bytes(self.commitment)
    }

    /// Get the proof size in bytes
    pub fn size(&self) -> usize {
        self.proof_bytes.len() + 32 + 32 + std::mem::size_of::<usize>()
    }

    /// Verify that this proof was created for a specific value
    ///
    /// This requires knowledge of the blinding factor (opening).
    /// Only use this when you have the secret opening information.
    ///
    /// # Arguments
    /// * `value` - The value to check against the commitment
    ///
    /// # Returns
    /// `true` if the commitment matches the value with the stored blinding
    ///
    /// # Example
    /// ```rust
    /// use aingle_zk::RangeProofGenerator;
    ///
    /// let generator = RangeProofGenerator::new(16);
    /// let proof = generator.prove(42).unwrap();
    ///
    /// // The prover retains the opening in memory.
    /// assert!(proof.verify_value(42));
    /// assert!(!proof.verify_value(43));
    /// ```
    pub fn verify_value(&self, value: u64) -> bool {
        if self.blinding.iter().all(|&b| b == 0) {
            return false; // No blinding available
        }

        self.to_pedersen()
            .verify(value, &CommitmentOpening::from_bytes(self.blinding))
    }

    /// Serialize to compact binary format
    ///
    /// More efficient than JSON for storage and transmission.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut bytes = Vec::new();

        // n_bits as u16 (2 bytes)
        bytes.extend_from_slice(&(self.n_bits as u16).to_le_bytes());

        // commitment (32 bytes)
        bytes.extend_from_slice(&self.commitment);

        // Keep the legacy field width without disclosing the opening.
        bytes.extend_from_slice(&[0; 32]);

        // proof_bytes length as u32 (4 bytes)
        bytes.extend_from_slice(&(self.proof_bytes.len() as u32).to_le_bytes());

        // proof_bytes
        bytes.extend_from_slice(&self.proof_bytes);

        bytes
    }

    /// Deserialize from compact binary format
    pub fn from_bytes(bytes: &[u8]) -> Result<Self> {
        if bytes.len() < 70 {
            return Err(ZkError::InvalidProof("Proof too short".into()));
        }

        let mut offset = 0;

        // Read n_bits
        let n_bits = u16::from_le_bytes([bytes[offset], bytes[offset + 1]]) as usize;
        offset += 2;

        // Read commitment
        let commitment: [u8; 32] = bytes[offset..offset + 32]
            .try_into()
            .map_err(|_| ZkError::InvalidProof("Invalid commitment length".into()))?;
        offset += 32;

        // Never import an opening supplied by a wire record.
        offset += 32;

        // Read proof_bytes length
        let proof_len = u32::from_le_bytes([
            bytes[offset],
            bytes[offset + 1],
            bytes[offset + 2],
            bytes[offset + 3],
        ]) as usize;
        offset += 4;

        // Read proof_bytes
        if bytes.len() - offset != proof_len {
            return Err(ZkError::InvalidProof("Invalid proof length".into()));
        }

        decode(&bytes[offset..])?;
        let proof_bytes = bytes[offset..].to_vec();

        Ok(Self {
            proof_bytes,
            commitment,
            n_bits,
            blinding: [0; 32],
        })
    }
}

/// Aggregated range proofs for multiple values
pub struct AggregatedRangeProof {
    /// Individual proofs
    proofs: Vec<RangeProof>,
}

impl AggregatedRangeProof {
    /// Create aggregated proofs for multiple values
    pub fn prove(values: &[u64], n_bits: usize) -> Result<Self> {
        let generator = RangeProofGenerator::new(n_bits);
        let proofs: Result<Vec<_>> = values.iter().map(|&v| generator.prove(v)).collect();

        Ok(Self { proofs: proofs? })
    }

    /// Verify all proofs
    pub fn verify(&self, n_bits: usize) -> Result<bool> {
        let generator = RangeProofGenerator::new(n_bits);
        for proof in &self.proofs {
            if !generator.verify(proof)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Get number of proofs
    pub fn len(&self) -> usize {
        self.proofs.len()
    }

    /// Check if empty
    pub fn is_empty(&self) -> bool {
        self.proofs.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_range_proof_valid() {
        let generator = RangeProofGenerator::new(32);

        // Value within range
        let value = 1000u64;
        let proof = generator.prove(value).unwrap();

        assert!(generator.verify(&proof).unwrap());
        assert!(proof.verify_value(value));
    }

    #[test]
    fn test_range_proof_boundary() {
        let generator = RangeProofGenerator::new(8); // Range [0, 256)

        // Maximum valid value
        let proof = generator.prove(255).unwrap();
        assert!(generator.verify(&proof).unwrap());

        // Zero
        let proof = generator.prove(0).unwrap();
        assert!(generator.verify(&proof).unwrap());
    }

    #[test]
    fn test_range_proof_out_of_range() {
        let generator = RangeProofGenerator::new(8); // Range [0, 256)

        // Value out of range
        let result = generator.prove(256);
        assert!(result.is_err());
    }

    #[test]
    fn test_aggregated_range_proofs() {
        let values = vec![10u64, 20, 30, 40];
        let proofs = AggregatedRangeProof::prove(&values, 16).unwrap();

        assert_eq!(proofs.len(), 4);
        assert!(proofs.verify(16).unwrap());
    }

    #[test]
    fn versioned_public_proofs_round_trip_and_verify_in_order() {
        let generator = RangeProofGenerator::new(8);
        let first = generator
            .prove_with_blinding(21, &Scalar::from(77u64))
            .unwrap();
        let second = generator.prove(5).unwrap();
        assert_eq!(
            first.to_pedersen(),
            PedersenCommitment::commit_with_blinding(21, &Scalar::from(77u64))
        );
        assert!(first.verify_value(21));
        assert!(!first.verify_value(22));
        assert!(first.proof_bytes.starts_with(b"AIBP+\x01"));
        let mut public = RangeProof::from_bytes(&first.to_bytes()).unwrap();
        assert!(generator.verify(&public).unwrap());
        public.commitment = second.commitment;
        assert_eq!(
            generator.verify_batch(&[first, public, second]).unwrap(),
            vec![true, false, true]
        );
        let full = RangeProofGenerator::new(64);
        assert!(full.verify(&full.prove(u64::MAX).unwrap()).unwrap());
    }

    #[test]
    fn unsupported_formats_do_not_fall_back_to_legacy_proofs() {
        let generator = RangeProofGenerator::new(8);
        let mut proof = generator.prove(12).unwrap();
        proof.proof_bytes = vec![0; 640];
        assert!(generator.verify(&proof).is_err());
        assert!(RangeProof::from_bytes(&proof.to_bytes()).is_err());
        assert!(RangeProofGenerator::new(7).prove(5).is_err());
    }

    #[test]
    fn test_range_proof_serialization() {
        let generator = RangeProofGenerator::new(16);
        let proof = generator.prove(42).unwrap();

        let json = serde_json::to_string(&proof).unwrap();
        let deserialized: RangeProof = serde_json::from_str(&json).unwrap();

        assert_eq!(proof.n_bits, deserialized.n_bits);
        assert_eq!(proof.commitment, deserialized.commitment);
        assert!(generator.verify(&deserialized).unwrap());
        assert!(!json.contains("blinding"));
        assert!(!format!("{proof:?}").contains(&format!("{:?}", proof.blinding)));
        assert_eq!(deserialized.blinding, [0; 32]);
        let mut bytes = proof.to_bytes();
        assert_eq!(bytes[34..66], [0; 32]);
        // A legacy wire record may still contain the private opening.
        bytes[34..66].copy_from_slice(&proof.blinding);
        let restored = RangeProof::from_bytes(&bytes).unwrap();
        assert_eq!(restored.blinding, [0; 32]);
        assert!(generator.verify(&restored).unwrap());
        assert!(!restored.verify_value(42));
    }
}

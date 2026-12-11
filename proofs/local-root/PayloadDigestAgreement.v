(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.

(* The same owned payload goes from Pool receipt verification to immutable
   reference verification. The observed value is the unkeyed content digest,
   not a record digest, member identity, or an unchecked receipt field. *)
Section Read.
Context {Payload Digest : Type}.
Variable hash : Payload -> Digest.
Variable eqb : Digest -> Digest -> bool.
Hypothesis eqb_exact : forall a b, eqb a b = true <-> a = b.

Definition verified_digest (bytes : Payload) (receipt : option Digest) :=
  match receipt with
  | Some expected => if eqb (hash bytes) expected then Some expected else None
  | None => Some (hash bytes)
  end.

Lemma verified_digest_is_observed bytes receipt digest :
  verified_digest bytes receipt = Some digest -> digest = hash bytes.
Proof.
  unfold verified_digest. destruct receipt as [expected|].
  - destruct (eqb (hash bytes) expected) eqn:E; [|discriminate].
    apply (proj1 (eqb_exact _ _)) in E. intros H. injection H as H. congruence.
  - now intros H; inversion H.
Qed.

Definition admit bytes receipt reference :=
  match verified_digest bytes receipt with
  | Some digest => eqb digest reference
  | None => false
  end.

Theorem shared_check_preserves_both_authorities bytes receipt reference :
  admit bytes receipt reference =
  (match receipt with Some expected => eqb (hash bytes) expected | None => true end)
  && eqb (hash bytes) reference.
Proof.
  unfold admit, verified_digest. destruct receipt as [expected|]; [|reflexivity].
  destruct (eqb (hash bytes) expected) eqn:E; [|reflexivity].
  apply (proj1 (eqb_exact _ _)) in E. now rewrite E.
Qed.
(* The decoder returns the same owned bytes it checked against its receipt.
   Keep the outer length check, but do not hash those exact bytes twice. *)
Theorem repeated_receipt_digest_is_redundant bytes expected length_ok :
  eqb (hash bytes) expected && (length_ok && eqb (hash bytes) expected) =
  eqb (hash bytes) expected && length_ok.
Proof. now destruct (eqb (hash bytes) expected), length_ok. Qed.
End Read.

(* The framing reader has already compared checksum(stored) to the
   checksum at the exact indexed birth. Only an unchanged return value
   can carry that observation. Other readers compute over the final bytes. *)
Section StoredChecksum.
Context {Payload Checksum : Type}.
Variable checksum : Payload -> Checksum.
Variable eqb : Checksum -> Checksum -> bool.
Hypothesis eqb_exact : forall a b, eqb a b = true <-> a = b.

Definition witness (stored : Payload) (indexed : Checksum) (unchanged : bool) :=
  if unchanged && eqb (checksum stored) indexed then Some indexed else None.
Definition observed returned evidence :=
  match evidence with Some checked => checked | None => checksum returned end.

Theorem same_buffer_preserves_manifest_checksum stored returned indexed unchanged manifest :
  (unchanged = true -> stored = returned) ->
  eqb (observed returned (witness stored indexed unchanged)) manifest =
  eqb (checksum returned) manifest.
Proof.
  intros Same. unfold witness, observed.
  destruct unchanged; simpl; [|reflexivity].
  rewrite (Same eq_refl). destruct (eqb (checksum returned) indexed) eqn:E; [|reflexivity].
  apply (proj1 (eqb_exact _ _)) in E. now rewrite E.
Qed.

Theorem transformed_or_reconstructed_has_no_witness stored indexed :
  witness stored indexed false = None.
Proof. reflexivity. Qed.
End StoredChecksum.

Print Assumptions same_buffer_preserves_manifest_checksum.
Print Assumptions transformed_or_reconstructed_has_no_witness.

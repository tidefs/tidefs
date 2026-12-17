(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List.
Import ListNotations.

Section RecordDigests.
  Context {byte digest domain : Type}.
  Variable hash : domain -> list byte -> digest.
  Variable encode : digest -> list byte.
  Variable eq_digest : digest -> digest -> bool.

  (* A hash state models the exact domain and bytes supplied so far. The
     implementation relies on BLAKE3 Hasher::clone preserving that state. *)
  Definition update (s : domain * list byte) (data : list byte) :=
    (fst s, snd s ++ data).
  Definition finish (s : domain * list byte) := hash (fst s) (snd s).

  Definition separate d prefix payload framing_head framing_tail :=
    let p := hash d (prefix ++ payload) in
    (p, hash d (prefix ++ encode p ++ framing_head ++ payload ++ framing_tail)).

  Definition shared d prefix payload framing_head framing_tail :=
    let s := update (d, []) prefix in
    let p := finish (update s payload) in
    let r := update (update (update (update s (encode p)) framing_head) payload) framing_tail in
    (p, finish r).

  Theorem shared_prefix_keeps_both_digests d prefix payload framing_head framing_tail :
    shared d prefix payload framing_head framing_tail =
    separate d prefix payload framing_head framing_tail.
  Proof. unfold shared, separate, update, finish; simpl. now repeat rewrite <- app_assoc. Qed.

  Inductive decision := PayloadMismatch | RecordMismatch | Exact.
  Definition verify wanted actual :=
    if eq_digest (fst wanted) (fst actual) then
      if eq_digest (snd wanted) (snd actual) then Exact else RecordMismatch
    else PayloadMismatch.

  Theorem shared_prefix_preserves_refusal wanted d prefix payload framing_head framing_tail :
    verify wanted (shared d prefix payload framing_head framing_tail) =
    verify wanted (separate d prefix payload framing_head framing_tail).
  Proof. now rewrite shared_prefix_keeps_both_digests. Qed.
End RecordDigests.

(* The native fast path specializes only public contexts. A pending first
   block uses no completed chunks: the body fork may overwrite otherwise
   unreachable scratch, and the original resumes with the same bytes and
   no completed chunks. This does not model BLAKE3 compression or Rust. *)
Section NativeSetup.
  Context {byte digest context key cv : Type}.
  Variable context_key : context -> key.
  Variable hash_material : key -> list byte -> digest.
  Variable encode : digest -> list byte.

  Definition first_block (k : key) (prefix : list byte) (scratch : list cv) :=
    (k, prefix, firstn 0 scratch).

  Theorem pending_prefix_ignores_scratch k prefix before after :
    first_block k prefix before = first_block k prefix after.
  Proof. reflexivity. Qed.

  Theorem cached_public_context_keeps_both_digests c k prefix payload head tail :
    k = context_key c ->
    shared hash_material encode k prefix payload head tail =
    separate (fun c' => hash_material (context_key c')) encode c prefix payload head tail.
  Proof. intros ->. rewrite shared_prefix_keeps_both_digests. reflexivity. Qed.

  Theorem cached_public_context_keeps_refusal c k prefix payload head tail eq_digest wanted :
    k = context_key c ->
    verify eq_digest wanted (shared hash_material encode k prefix payload head tail) =
    verify eq_digest wanted
      (separate (fun c' => hash_material (context_key c')) encode c prefix payload head tail).
  Proof. intro H. now rewrite (cached_public_context_keeps_both_digests c k prefix payload head tail H). Qed.
End NativeSetup.

Print Assumptions shared_prefix_keeps_both_digests.
Print Assumptions shared_prefix_preserves_refusal.
Print Assumptions pending_prefix_ignores_scratch.
Print Assumptions cached_public_context_keeps_both_digests.
Print Assumptions cached_public_context_keeps_refusal.

(* The userspace Store and native admission both check the entire suffix
   after the two digests. The common framing decoder checks the last 28
   bytes and the callers check the first four. Exact field positions and
   BLAKE3 are outside this model. *)
Definition padding_zero := forallb (Nat.eqb 0).
Definition ordinary_frame (padding : list nat) (digest_checks : bool) :=
  padding_zero padding && digest_checks.

Theorem ordinary_frame_accepts_only_zero_padding padding digest_checks :
  ordinary_frame padding digest_checks = true <->
    Forall (fun byte => byte = 0) padding /\ digest_checks = true.
Proof.
  unfold ordinary_frame, padding_zero.
  rewrite Bool.andb_true_iff, forallb_forall, Forall_forall.
  split; intros [Hz Hd]; split; auto; intros b Hb.
  - symmetry; apply Nat.eqb_eq, Hz, Hb.
  - apply Nat.eqb_eq; symmetry; apply Hz, Hb.
Qed.

Theorem ordinary_frame_preserves_checks_on_zero_padding n digest_checks :
  ordinary_frame (repeat 0 n) digest_checks = digest_checks.
Proof.
  unfold ordinary_frame, padding_zero.
  induction n; simpl; auto.
Qed.

Theorem whole_suffix_matches_native_acceptance old_fields padding checks :
  ordinary_frame (old_fields ++ padding) checks =
  (padding_zero old_fields && padding_zero padding) && checks.
Proof. unfold ordinary_frame, padding_zero. now rewrite forallb_app. Qed.

Print Assumptions ordinary_frame_accepts_only_zero_padding.
Print Assumptions ordinary_frame_preserves_checks_on_zero_padding.
Print Assumptions whole_suffix_matches_native_acceptance.

(* The framing picked by an observed indexed Pool PUT must still require
   production integrity. A matching historical location tuple is not enough.
   Decoding, digest correctness and the read of the held location are trusted
   boundaries here, not properties of this Boolean model. *)
Definition bound_raw_frame (current exact_location production_integrity : bool) :=
  current && exact_location && production_integrity.

Theorem indexed_pool_read_requires_current_integrity current exact checks :
  bound_raw_frame current exact checks = true -> current = true /\ checks = true.
Proof. unfold bound_raw_frame; intros H; repeat rewrite andb_true_iff in H; tauto. Qed.

Theorem historical_frame_at_exact_pool_location_refuses checks :
  bound_raw_frame false true checks = false.
Proof. reflexivity. Qed.

Theorem indexed_pool_read_preserves_current_checks exact checks :
  bound_raw_frame true exact checks = (exact && checks)%bool.
Proof. reflexivity. Qed.

Print Assumptions indexed_pool_read_requires_current_integrity.
Print Assumptions historical_frame_at_exact_pool_location_refuses.
Print Assumptions indexed_pool_read_preserves_current_checks.

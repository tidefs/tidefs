(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Lia NArith.NArith.

(* Fixed logical spans, not a split by the number of present entries. A sparse
   leaf can be absent, but it does not transfer its range to a neighbour. *)
Definition leaf_of (span offset : nat) := offset / span.
Definition touched (span start count : nat) :=
  match count with
  | 0 => 0
  | S tail => S (leaf_of span (start + tail) - leaf_of span start)
  end.

Theorem leaf_interval_matches_the_requested_bytes span start tail leaf :
  0 < span ->
  (leaf_of span start <= leaf <= leaf_of span (start + tail)) <->
  exists byte, start <= byte <= start + tail /\ leaf_of span byte = leaf.
Proof.
  intros Span. unfold leaf_of. split.
  - intros [First Last].
    pose proof (Nat.div_mod start span ltac:(lia)) as Start.
    pose proof (Nat.mod_upper_bound start span ltac:(lia)) as Limit.
    pose proof (Nat.div_mod (start + tail) span ltac:(lia)) as End.
    destruct (Nat.eq_dec leaf (start / span)) as [->|Other].
    + exists start. lia.
    + exists (leaf * span). split; [nia|].
      rewrite Nat.div_mul by lia. reflexivity.
  - intros [byte [[First Last] <-]].
    split; apply Nat.Div0.div_le_mono; lia.
Qed.

Theorem bounded_span_touches_at_most_one_extra_leaf span start count leaves :
  0 < span -> count <= leaves * span ->
  touched span start count <= S leaves.
Proof.
  intros Span Bounded. destruct count as [|tail]; [cbn [touched]; lia|].
  cbn [touched]. unfold leaf_of.
  pose proof (Nat.div_mod start span ltac:(lia)) as Start.
  pose proof (Nat.mod_upper_bound start span ltac:(lia)) as Remainder.
  assert (End : (start + tail) / span < S (start / span + leaves)).
  { apply Nat.Div0.div_lt_upper_bound; nia. }
  lia.
Qed.

Theorem aligned_span_touches_no_extra_leaf span start tail leaves :
  0 < span -> start mod span = 0 -> S tail <= leaves * span ->
  touched span start (S tail) <= leaves.
Proof.
  intros Span Aligned Bounded. cbn [touched]. unfold leaf_of.
  pose proof (Nat.div_mod start span ltac:(lia)) as Start.
  assert (End : (start + tail) / span < start / span + leaves).
  { apply Nat.Div0.div_lt_upper_bound; nia. }
  lia.
Qed.

(* At most one walk per leaf crossing in an uninterrupted sequential view.
   No reuse of an ancestor across walks is assumed. The selected root and
   any receipt/envelope overhead are charged separately. *)
Definition page_budget span start count depth := touched span start count * S depth.

Theorem fixed_window_budget span start count leaves depth :
  0 < span -> count <= leaves * span ->
  page_budget span start count depth <= S leaves * S depth.
Proof.
  intros Span Length. unfold page_budget.
  apply Nat.mul_le_mono_r. now apply bounded_span_touches_at_most_one_extra_leaf.
Qed.

(* The fixture uses 128 KiB chunks and 32 chunk numbers per leaf. Compute
   these examples in chunk units to avoid unary evaluation of MiB values. *)
Example fixture_eight_mib_from_four_mib : page_budget 32 32 64 1 = 4.
Proof. reflexivity. Qed.

Example misaligned_window_needs_the_extra_walk : page_budget 32 33 64 1 = 6.
Proof. reflexivity. Qed.

Example two_chunks_can_cross_a_leaf : touched 32 31 2 = 2.
Proof. reflexivity. Qed.

(* With 4 MiB leaf spans, seven levels of fanout 64 can cover the entire
   64-bit byte-address space; this is a geometry ceiling, not a file limit. *)
Example seven_parent_levels_cover_64_bits : (2 ^ 64 = (2 ^ 22) * 64 ^ 7)%N.
Proof. reflexivity. Qed.

Example deep_window_page_byte_budget : (3 * (7 + 1) * 4096 = 98304)%N.
Proof. reflexivity. Qed.

(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith List Lia.
Import ListNotations.

(* Fixed-width little-endian digits in a known base. A zero high digit is
   permitted when the width comes from the member. *)
Section Digits.
  Variable base : nat.
  Hypothesis base_positive : 0 < base.
  Fixpoint encode (width value : nat) : list nat :=
    match width with
    | 0 => []
    | S n => value mod base :: encode n (value / base)
    end.
  Fixpoint decode (bytes : list nat) : nat :=
    match bytes with [] => 0 | b :: rest => b + base * decode rest end.

  Lemma encoded_width width value : length (encode width value) = width.
  Proof. revert value. induction width; simpl; auto. Qed.

  Theorem bounded_digits_round_trip width value :
    value < base ^ width -> decode (encode width value) = value.
  Proof.
    revert value. induction width as [| width IH]; intros value V; simpl in *.
    - lia.
    - rewrite IH.
      + pose proof (Nat.div_mod value base ltac:(lia)). nia.
      + apply Nat.div_lt_upper_bound; lia.
  Qed.
End Digits.

(* Key, kind/length tag, and checksum have fixed widths. The entry's address
   can move anywhere on the same member without changing its charge. *)
Definition entry base offset_width sequence_width length_width offset sequence size :=
  encode base offset_width offset ++ encode base sequence_width sequence ++
  encode base length_width size.

Theorem same_member_relocation_preserves_charge b ow sw lw old new birth size :
  length (entry b ow sw lw old birth size) =
  length (entry b ow sw lw new birth size).
Proof. unfold entry. now rewrite !length_app, !encoded_width. Qed.

(* The current raw format authenticates the address width and omission count.
   Each omission still carries a full key and digest. The quote and encoder
   use this same layout, even if a retained row moves or a birth advances. *)
Definition row_bytes member_width := 32 + member_width + member_width + 8 + 8 + 1.
Definition header_bytes omissions := 17 + omissions * 64.
Definition inventory_bytes member_width omissions rows :=
  header_bytes omissions + rows * row_bytes member_width.
Definition inventory_rows member_width omissions bytes :=
  (bytes - header_bytes omissions) / row_bytes member_width.

Theorem charged_rows_fit member_width omissions bytes rows :
  header_bytes omissions <= bytes ->
  (inventory_bytes member_width omissions rows <= bytes <->
    rows <= inventory_rows member_width omissions bytes).
Proof.
  unfold inventory_bytes, inventory_rows. intros Hbytes.
  assert (W : 0 < row_bytes member_width) by (unfold row_bytes; lia).
  split.
  - intros Fits. apply Nat.div_le_lower_bound; lia.
  - intros Fits.
    pose proof (Nat.mul_div_le (bytes - header_bytes omissions)
                (row_bytes member_width) ltac:(lia)); nia.
Qed.

Theorem compact_saves_space member_width omissions rows :
  member_width <= 7 -> rows > 0 ->
  inventory_bytes member_width omissions rows < 16 + omissions * 64 + rows * 65.
Proof. unfold inventory_bytes, header_bytes, row_bytes. nia. Qed.

Theorem omission_record_cost_unchanged member_width omissions rows :
  inventory_bytes member_width (S omissions) rows =
  inventory_bytes member_width omissions rows + 64.
Proof. unfold inventory_bytes, header_bytes. lia. Qed.

(* The successful Store report supplies the written checkpoint byte count.
   A written inventory mutates media even when every live key stays selected
   and no segment is retired. A zero-byte report leaves the existing
   segmented-compaction indicators in control. This models the report, not
   how the Store chooses, installs, or recovers a checkpoint. *)
Definition compaction_report_mutates (raw_bytes : nat) (other_changes : bool) : bool :=
  match raw_bytes with
  | 0 => other_changes
  | S _ => true
  end.

Theorem no_reported_mutation_iff_no_writes_or_other_changes raw_bytes other_changes :
  compaction_report_mutates raw_bytes other_changes = false <->
    raw_bytes = 0 /\ other_changes = false.
Proof. destruct raw_bytes, other_changes; simpl; intuition discriminate. Qed.

Print Assumptions bounded_digits_round_trip.
Print Assumptions same_member_relocation_preserves_charge.
Print Assumptions charged_rows_fit.
Print Assumptions compact_saves_space.
Print Assumptions omission_record_cost_unchanged.
Print Assumptions no_reported_mutation_iff_no_writes_or_other_changes.

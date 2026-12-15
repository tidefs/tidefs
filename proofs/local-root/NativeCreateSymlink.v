(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Import ListNotations.

(* The planner appends directory pages, parent inode, child inode, parent
   directory, chunk, layout, superblock, manifest and signed root. Every
   object consumes one birth and two sequence numbers (object and receipt).
   This model assumes checked, nonwrapping arithmetic and a vacancy check. *)
Definition objects pages := pages + 8.
Definition chunk_index pages := pages + 3.
Definition parent_directory_seq first pages := first + 2 * (pages + 2).
Definition chunk_seq first pages := first + 2 * chunk_index pages.
Definition chunk_birth first_birth pages := first_birth + chunk_index pages.
Definition witnessed_seq first pages := first + 2 * objects pages.
Definition witnessed_birth first_birth pages := first_birth + objects pages.

Theorem recovered_chunk_position first pages :
  chunk_seq first pages = parent_directory_seq first pages + 2.
Proof. unfold chunk_seq, chunk_index, parent_directory_seq; lia. Qed.

Theorem recovered_first_sequence first pages :
  witnessed_seq first pages - 2 * 8 - 2 * pages = first.
Proof. unfold witnessed_seq, objects; lia. Qed.

Theorem recovered_first_birth birth pages :
  witnessed_birth birth pages - objects pages = birth.
Proof. unfold witnessed_birth; lia. Qed.

Theorem chunk_precedes_layout first pages :
  chunk_seq first pages + 2 < witnessed_seq first pages /\
  chunk_birth first pages + 1 < witnessed_birth first pages.
Proof. unfold chunk_seq, chunk_birth, chunk_index, witnessed_seq, witnessed_birth, objects; lia. Qed.

(* Staged payload is only request input. Prepared replay accepts when
   the same planner reproduces the authenticated binding, checked in the
   concrete implementation by full successor and receipted object equality.
   Here equality is on abstract exact target/placement pairs. *)
Definition selected (payload : list nat) := payload.
Definition seal (authenticated proposed : list nat) (want_birth actual_birth : nat) :=
  if list_eq_dec Nat.eq_dec authenticated proposed then
    if Nat.eq_dec want_birth actual_birth then Some (selected proposed) else None
  else None.

Theorem sealing_keeps_exact_payload and_payload proposed birth actual observed :
  seal and_payload proposed birth actual = Some observed ->
  observed = and_payload /\ actual = birth.
Proof.
  unfold seal, selected.
  destruct (list_eq_dec Nat.eq_dec and_payload proposed) as [E|E]; [|discriminate].
  destruct (Nat.eq_dec birth actual) as [G|G]; [|discriminate].
  intros H. injection H as H. split; congruence.
Qed.

(* The manifest is a logical ordering, not the physical append order.
   The user-space reconstruction emits content rows before the inode. *)
Inductive row := Inode | Layout | Chunk | Tail.
Definition add_symlink before after := before ++ [Layout; Chunk; Inode] ++ after.
Definition reconstruct_symlink before after := (before ++ [Layout; Chunk]) ++ [Inode] ++ after.
Theorem canonical_handoff before after :
  add_symlink before after = reconstruct_symlink before after.
Proof. unfold add_symlink, reconstruct_symlink. rewrite <- app_assoc. reflexivity. Qed.

(* The retained NUL-terminated target and the temporary resident
   extent overlap during verification. The quote reserves both. *)
Theorem quoted_link_fits available len extent_header chunk_header :
  len + 1 + (extent_header + chunk_header + len) <= available ->
  extent_header + chunk_header + len <= available - (len + 1).
Proof. lia. Qed.

Print Assumptions recovered_chunk_position.
Print Assumptions recovered_first_sequence.
Print Assumptions recovered_first_birth.
Print Assumptions chunk_precedes_layout.
Print Assumptions sealing_keeps_exact_payload.
Print Assumptions canonical_handoff.
Print Assumptions quoted_link_fits.

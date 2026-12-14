(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Import ListNotations.
Section Read.
Context {Byte : Type}.
Variable zero : Byte.

(* The caller has locked a contiguous batch of clean folios and checked
   the group against the held immutable view. Unpublished folios cannot
   be consumed. A checked body read supplies exact selected bytes; an
   integrity, I/O or copy failure supplies None, even after a partial fill.
   Linux page locks, eviction and member custody are premises, not modeled. *)
Definition fill (width in_file : nat) (checked : option (list Byte)) : option (list Byte) :=
  match checked with
  | Some bytes => if (length bytes =? in_file) && (in_file <=? width)
                  then Some (bytes ++ repeat zero (width - in_file)) else None
  | None => None
  end.

Lemma complete_checked_fill width in_file bytes :
  length bytes = in_file -> in_file <= width ->
  fill width in_file (Some bytes) = Some (bytes ++ repeat zero (width - in_file)).
Proof. unfold fill. intros L H. rewrite L, Nat.eqb_refl, (proj2 (Nat.leb_le _ _) H). reflexivity. Qed.

Lemma page_prefix_matches_selected width in_file bytes wanted :
  length bytes = in_file -> in_file <= width -> wanted <= in_file ->
  option_map (firstn wanted) (fill width in_file (Some bytes)) = Some (firstn wanted bytes).
Proof. intros L H W. rewrite complete_checked_fill by assumption. simpl.
  rewrite firstn_app, L. replace (wanted - in_file) with 0 by lia. now rewrite app_nil_r. Qed.

Lemma fully_initialized width in_file bytes :
  length bytes = in_file -> in_file <= width ->
  option_map (@length Byte) (fill width in_file (Some bytes)) = Some width.
Proof. intros L H. rewrite complete_checked_fill by assumption. simpl.
  rewrite length_app, repeat_length, L. f_equal. lia. Qed.

Lemma fault_never_publishes width in_file : fill width in_file None = None.
Proof. reflexivity. Qed.

Lemma short_copy_never_publishes width in_file bytes :
  length bytes < in_file -> fill width in_file (Some bytes) = None.
Proof. intros H. unfold fill. assert (N : length bytes <> in_file) by lia. rewrite (proj2 (Nat.eqb_neq _ _) N). reflexivity. Qed.

(* A folio whose valid copy has been evicted cannot satisfy a fresh read.
   Ordinary cache hits may continue to use an already verified copy. *)
Definition visible cached width in_file checked :=
  match cached with Some old => Some old | None => fill width in_file checked end.
Lemma after_eviction_requires_verification width in_file :
  visible None width in_file None = None.
Proof. reflexivity. Qed.
End Read.
Print Assumptions complete_checked_fill.
Print Assumptions page_prefix_matches_selected.
Print Assumptions fully_initialized.
Print Assumptions fault_never_publishes.
Print Assumptions short_copy_never_publishes.
Print Assumptions after_eviction_requires_verification.

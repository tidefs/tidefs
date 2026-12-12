(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith List Lia.
Import ListNotations.

(* Full grains retain their exact receipt and bytes. Only the EOF grain
   (when short) and following grain can be written by a bounded request. *)
Section Growth.
Context {Byte Receipt : Type}.
Definition Chunk := (Receipt * list Byte)%type.
Definition bytes (full : list Chunk) (tail : list Byte) :=
  concat (map snd full) ++ tail.

Definition replace_tail (stable : list Chunk) (changed : list Chunk) := stable ++ changed.

Theorem stable_receipts_retained (full staged : list Chunk) n old :
  nth_error full n = Some old -> nth_error (replace_tail full staged) n = Some old.
Proof.
  intros H. unfold replace_tail. rewrite nth_error_app1; [assumption|].
  apply nth_error_Some. rewrite H. discriminate.
Qed.

Theorem chunk_boundary_preserves_bytes (full staged : list Chunk) tail added :
  concat (map snd staged) = tail ++ added ->
  bytes (replace_tail full staged) [] = bytes full tail ++ added.
Proof.
  intros H. unfold bytes, replace_tail.
  rewrite map_app. rewrite concat_app.
  transitivity (concat (map snd full) ++ concat (map snd staged)).
  - apply app_nil_r.
  - transitivity (concat (map snd full) ++ (tail ++ added)).
    + exact (f_equal (app (concat (map snd full))) H).
    + apply app_assoc.
Qed.

Definition selected (verified : bool) (old next : list Chunk) := if verified then next else old.

Theorem no_partial_receipt_selection verified (old next : list Chunk) :
  selected verified old next = old \/ (verified = true /\ selected verified old next = next).
Proof. destruct verified; simpl; auto. Qed.
End Growth.

(* One publication consumes at most one grain from a possibly larger
   request. A short predecessor plus that prefix occupy at most two grains. *)
Definition accepted (grain request : nat) := Nat.min grain request.

Theorem one_grain_request_fits_two_staged_chunks grain tail request :
  tail < grain -> tail + accepted grain request < 2 * grain.
Proof. unfold accepted. pose proof (Nat.le_min_l grain request). lia. Qed.

Theorem reported_prefix_leaves_exact_unconsumed_suffix grain (request : list nat) :
  let n := accepted grain (length request) in
  length (firstn n request) = n /\ request = firstn n request ++ skipn n request.
Proof.
  simpl. unfold accepted. split.
  - rewrite firstn_length. apply Nat.min_l. apply Nat.le_min_r.
  - symmetry. apply firstn_skipn.
Qed.

Print Assumptions one_grain_request_fits_two_staged_chunks.
Print Assumptions reported_prefix_leaves_exact_unconsumed_suffix.
Print Assumptions stable_receipts_retained.
Print Assumptions chunk_boundary_preserves_bytes.
Print Assumptions no_partial_receipt_selection.

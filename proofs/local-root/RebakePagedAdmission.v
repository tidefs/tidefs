(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool Lia.

Definition logical_bytes entries := 36 + 44 * entries.
Definition fits (entries decoded scratch pages reads : nat) :=
  (entries <=? decoded) && (logical_bytes entries <=? scratch) &&
  (pages <=? reads).

Theorem admitted_envelope entries decoded scratch pages reads :
  fits entries decoded scratch pages reads = true ->
  entries <= decoded /\ logical_bytes entries <= scratch /\ pages <= reads.
Proof. unfold fits; rewrite !andb_true_iff, !Nat.leb_le; intuition. Qed.

Theorem logical_length_is_single_valued a b :
  logical_bytes a = logical_bytes b -> a = b.
Proof. unfold logical_bytes; lia. Qed.

Definition inline_bytes := 2 * (256 * 1024).

(* Arithmetic only; the Rust caller must authenticate the count and check
   multiplication/addition before allocation, including on narrow hosts. *)
Theorem small_signed_graph_cannot_be_paged entries :
  entries <= 32 -> logical_bytes entries <= inline_bytes.
Proof. unfold logical_bytes, inline_bytes; lia. Qed.

(* Metadata-body grant is separate from the decoded/assembled scratch
   limit. Bytes already issued for the root and marker are not refunded;
   the reserved final root reread is not available to the page wave. *)
Theorem page_wave_preserves_final_read total issued final entries :
  issued + final <= total -> logical_bytes entries <= total - issued - final ->
  issued + logical_bytes entries + final <= total.
Proof. lia. Qed.

Print Assumptions admitted_envelope.
Print Assumptions logical_length_is_single_valued.
Print Assumptions small_signed_graph_cannot_be_paged.
Print Assumptions page_wave_preserves_final_read.

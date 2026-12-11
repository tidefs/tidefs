(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List ZArith Lia.
Import ListNotations.
Open Scope Z_scope.

(* The small gaps are bounded by byte length, not sector-rounded lengths.
   Each independent data frame requires a whole contiguous slot, and only the
   main gap can contain a reserve. Allow free rearrangement inside that gap
   and count the chosen inventory only once. This upper bound deliberately
   does not charge successor staging or newly published control records. *)
Definition body_bytes : Z := 131340.
Definition reserve_and_stop : Z := 8371200 + 96.
Definition measured_inventory : Z := 258048.
(* Round the free range inward for aligned staging, but let detached
   frames use up to 4095 additional bytes at each edge. *)
Definition main_gap : Z := 11874304 + 8190.
Definition small_gap_bound : Z := 102400.

Lemma small_gap_cannot_hold_frame gap n :
  0 <= n -> gap <= small_gap_bound -> n * body_bytes <= gap -> n = 0.
Proof. unfold small_gap_bound, body_bytes; lia. Qed.

Lemma no_frames_in_small_gaps gaps frames :
  Forall2 (fun (gap n : Z) => 0 <= n /\ gap <= small_gap_bound /\ n * body_bytes <= gap) gaps frames ->
  fold_right Z.add 0 frames = 0.
Proof.
  intro fit. induction fit as [|gap n gaps frames (nonneg & cap & fits) rest ih]; simpl.
  - reflexivity.
  - rewrite (small_gap_cannot_hold_frame gap n nonneg cap fits), ih. reflexivity.
Qed.

(* Splitting one file across an arbitrary number of publications never
   changes the bytes occupied by the surviving bodies. *)
Lemma prefixes_conserve_body_bytes prefixes :
  fold_right Z.add 0 (map (fun n => n * body_bytes) prefixes) =
  fold_right Z.add 0 prefixes * body_bytes.
Proof. induction prefixes; simpl; lia. Qed.

Theorem stable_geometry_fits_at_most_26_even_with_free_inventory prefixes :
  reserve_and_stop + fold_right Z.add 0 (map (fun n => n * body_bytes) prefixes) <= main_gap ->
  fold_right Z.add 0 prefixes <= 26.
Proof.
  rewrite prefixes_conserve_body_bytes. unfold body_bytes, reserve_and_stop, main_gap. lia.
Qed.

Theorem stable_geometry_fits_at_most_24_with_measured_inventory prefixes :
  measured_inventory + reserve_and_stop + fold_right Z.add 0 (map (fun n => n * body_bytes) prefixes) <= main_gap ->
  fold_right Z.add 0 prefixes <= 24.
Proof.
  rewrite prefixes_conserve_body_bytes. unfold body_bytes, reserve_and_stop, measured_inventory, main_gap. lia.
Qed.

Theorem whole_file_needs_additional_main_gap_bytes prefixes added inventory :
  0 <= inventory -> fold_right Z.add 0 prefixes = 32 ->
  inventory + reserve_and_stop + fold_right Z.add 0 (map (fun n => n * body_bytes) prefixes) <= main_gap + added ->
  691682 + inventory <= added.
Proof.
  rewrite prefixes_conserve_body_bytes. unfold body_bytes, reserve_and_stop, main_gap. lia.
Qed.

Print Assumptions small_gap_cannot_hold_frame.
Print Assumptions no_frames_in_small_gaps.
Print Assumptions prefixes_conserve_body_bytes.
Print Assumptions stable_geometry_fits_at_most_26_even_with_free_inventory.
Print Assumptions stable_geometry_fits_at_most_24_with_measured_inventory.
Print Assumptions whole_file_needs_additional_main_gap_bytes.

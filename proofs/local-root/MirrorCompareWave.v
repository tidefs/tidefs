(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List.
Import ListNotations.
Section Compare.
  Context {Target Evidence : Type}.
  Variable read_target : Target -> Evidence.
  Variable classify : list Evidence -> bool.
  (* A joined comparison has the same two target positions as the serial
     comparison; neither observation grants authority by itself. *)
  Theorem joined_pair_preserves_classification left right :
    let evidence_left := read_target left in
    let evidence_right := read_target right in
    classify [evidence_left; evidence_right] = classify (map read_target [left; right]).
  Proof. reflexivity. Qed.
End Compare.

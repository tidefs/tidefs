(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Bool.Bool.

(* The verified layout token names the full layout, not a projected window.
   Guard continuity includes the owner, dataset, inode, and current mapping.
   Neither cached bytes nor equal offsets establish continuity. *)
Section Read.
  Context {Layout Reply : Type}.
  Variable read_selected : Layout -> Reply.

  Definition guarded_fallback (same_guard : bool) (loaded current : Layout) :=
    read_selected (if same_guard then loaded else current).

  Theorem fallback_matches_a_fresh_read held loaded current :
    (held = true -> loaded = current) ->
    guarded_fallback held loaded current = read_selected current.
  Proof. destruct held; simpl; auto. intros Equal. now rewrite Equal. Qed.

  Theorem fallback_after_unlock_ignores_the_prior_layout loaded current :
    guarded_fallback false loaded current = read_selected current.
  Proof. reflexivity. Qed.
End Read.

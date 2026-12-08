(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.

Section Read.
Context {Frame : Type} (checks : Frame -> bool).
Definition result (authority : bool) (cached : option Frame) (member : option Frame) :=
  if authority then
    match cached with
    | Some frame => if checks frame then Some frame else member
    | None => member
    end
  else None.

Theorem no_cache_can_supply_authority cached member :
  result false cached member = None.
Proof. reflexivity. Qed.

Theorem bad_cache_uses_exact_fallback frame member :
  checks frame = false -> result true (Some frame) member = result true None member.
Proof. intros Bad; unfold result; now rewrite Bad. Qed.

Theorem cache_supplied_frame_passed_check frame member :
  result true (Some frame) member = Some frame -> member <> Some frame -> checks frame = true.
Proof. unfold result; now destruct (checks frame); intuition. Qed.
End Read.

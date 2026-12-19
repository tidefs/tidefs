(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Bool.Bool Lia.

(* Ready flags describe exact collected data placements, not FUSE requests
   in the kernel or bodies posted to the provider. A mkdir receives one
   owner turn; it selects without waiting for either flag to change. *)
Definition capture (first second : bool) := (first, second).
Definition included (flag : bool) := if flag then 1 else 0.
Definition count (ready : bool * bool) := included (fst ready) + included (snd ready).
Definition write_pages := 5 * 9 + 1 + 2 * 9.
Definition mkdir_pages := 2 * 9 + 4.
Definition control_pages := 20.

Theorem unready_body_cannot_prevent_mkdir :
  count (capture false false) = 0 /\ count (capture true false) = 1.
Proof. split; reflexivity. Qed.

Theorem unselected_grants_and_control_stay_funded free issued selected used :
  selected <= issued ->
  mkdir_pages + issued * write_pages + control_pages <= free ->
  used <= mkdir_pages + selected * write_pages ->
  (issued - selected) * write_pages + control_pages <= free - used.
Proof. unfold write_pages, mkdir_pages, control_pages in *. lia. Qed.

Record view := { directory : nat; alpha : nat; beta : nat }.
Definition new_view (base : view) (ready : bool * bool) name bytes_a bytes_b :=
  {| directory := name;
     alpha := if fst ready then bytes_a else alpha base;
     beta := if snd ready then bytes_b else beta base |}.

(* A witness alone is not a newer normal copy. Once a newer normal copy
   wins, the importer validates that closure, without fallback. *)
Definition recover (old new : view) (new_normal exact : bool) : option view :=
  if new_normal then if exact then Some new else None else Some old.

Theorem both_ready_crash_cut_is_complete old name a b :
  let new := new_view old (capture true true) name a b in
  recover old new false true = Some old /\
  recover old new true true = Some {| directory := name; alpha := a; beta := b |} /\
  recover old new true false = None.
Proof. repeat split; reflexivity. Qed.

(* One already-ready write alone or a directory with no sibling can
   select. There is no issued-but-incomplete result in the new view. *)
Theorem incomplete_body_stays_old old name a b :
  beta (new_view old (capture true false) name a b) = beta old.
Proof. reflexivity. Qed.

Print Assumptions unready_body_cannot_prevent_mkdir.
Print Assumptions unselected_grants_and_control_stay_funded.
Print Assumptions both_ready_crash_cut_is_complete.
Print Assumptions incomplete_body_stays_old.

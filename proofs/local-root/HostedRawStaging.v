(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool.

(* The provisional birth is private until a send succeeds or its key is
   offered as another operation's predecessor. Only the exact tail can
   be restored. An unknown terminal is never a cancellation witness. *)
Inductive batch := Private | Exposed | Selected | Fenced.
Definition cancel p (exact_tail no_send : bool) :=
  match p with Private => exact_tail && no_send | _ => false end.
Theorem no_send_refunds_exact_tail : cancel Private true true = true.
Proof. reflexivity. Qed.
Theorem exposed_never_refunds tail no_send : cancel Exposed tail no_send = false.
Proof. reflexivity. Qed.

(* A written but unselected receipt survives replay history. The selected
   view keeps its predecessor until the selector joins. *)
Inductive append := Gathered | Submitted | Written | Chosen | Lost.
Definition replayed p := match p with Written | Chosen => true | _ => false end.
Definition selected p := match p with Chosen => true | _ => false end.
Definition confirm p (exact_terminal : bool) :=
  match p with Submitted => if exact_terminal then Written else Lost | _ => Lost end.
Definition choose p := match p with Written => Chosen | _ => Lost end.
Theorem seal_or_send_is_not_written : replayed Gathered = false /\ replayed Submitted = false.
Proof. split; reflexivity. Qed.
Theorem written_receipt_retains_predecessor :
  replayed (confirm Submitted true) = true /\ selected (confirm Submitted true) = false.
Proof. split; reflexivity. Qed.
Theorem failed_stop_never_selects : selected (choose (confirm Submitted false)) = false.
Proof. reflexivity. Qed.
Definition choose_mirror left right :=
  if replayed left && replayed right then (choose left, choose right) else (left, right).
Theorem mirror_cannot_select_on_first_completion :
  choose_mirror (confirm Submitted true) Submitted = (Written, Submitted).
Proof. reflexivity. Qed.
Theorem mirror_can_select_after_both_writes : choose_mirror Written Written = (Chosen, Chosen).
Proof. reflexivity. Qed.

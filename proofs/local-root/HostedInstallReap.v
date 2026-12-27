(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.

Inductive body := Lent | Reaped | Failed | Selecting | Joined | Fenced.
Inductive status := NotReady | ExactSuccess | ExactError | Unknown.

Definition reap (b : body) (s : status) : body :=
  match b, s with
  | Lent, ExactSuccess => Reaped
  | Lent, ExactError => Failed
  | Lent, Unknown => Fenced
  | _, _ => b
  end.

Definition begin_selection (b : body) (selector_busy : bool) : body :=
  match b, selector_busy with Reaped, false => Selecting | _, _ => b end.

Definition has_port (b : body) := match b with Lent | Fenced => true | _ => false end.
Definition has_reservation (b : body) := match b with Joined => false | _ => true end.
Definition has_turn := has_reservation.
Definition has_witness (b : body) := match b with Reaped => true | _ => false end.

Theorem reaping_returns_port_not_authority :
  let b := reap Lent ExactSuccess in
  has_port b = false /\ has_reservation b = true /\ has_turn b = true /\ has_witness b = true.
Proof. repeat split. Qed.

Theorem older_selector_excludes_advance b s :
  begin_selection (reap b s) true = reap b s.
Proof. destruct b, s; reflexivity. Qed.

Theorem failed_install_keeps_grant_and_cannot_select busy :
  has_reservation (reap Lent ExactError) = true /\
  begin_selection (reap Lent ExactError) busy = Failed.
Proof. destruct busy; split; reflexivity. Qed.

Theorem unknown_custody_is_not_reaped :
  reap Lent Unknown = Fenced /\ has_port (reap Lent Unknown) = true.
Proof. split; reflexivity. Qed.

Print Assumptions reaping_returns_port_not_authority.
Print Assumptions older_selector_excludes_advance.
Print Assumptions failed_install_keeps_grant_and_cannot_select.
Print Assumptions unknown_custody_is_not_reaped.

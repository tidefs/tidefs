(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.

Inductive Admission := Ordinary | Wait | Failed | Observe.
Definition admit (hosted online supported exact : bool) :=
  if negb hosted then Ordinary else
  if negb online then Wait else
  if negb supported then Failed else
  if exact then Observe else Wait.
Definition may_advance decision matched authenticated :=
  match decision with
  | Ordinary | Observe => matched && authenticated
  | Wait | Failed => false
  end.

Theorem no_offline_observation s e : admit true false s e = Wait.
Proof. reflexivity. Qed.
Theorem no_hosted_shadow_read o s e : admit true o s e <> Ordinary.
Proof. destruct o, s, e; discriminate. Qed.
Theorem wait_keeps_position m a : may_advance Wait m a = false.
Proof. reflexivity. Qed.
Theorem failed_keeps_position m a : may_advance Failed m a = false.
Proof. reflexivity. Qed.
Theorem observed_needs_authentication m : may_advance Observe m false = false.
Proof. destruct m; reflexivity. Qed.

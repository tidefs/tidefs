(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.Bool.

Inductive role := ReadOnly | Writable.
Inductive warm := Untouched | Guarded | Eligible.
Definition prepare (r : role) (eligible : bool) := match r with
  | ReadOnly => Untouched | Writable => if eligible then Eligible else Guarded end.
Definition expose registered alive := registered && alive.
Definition first_install warm_result registered alive :=
  match warm_result with Eligible => expose registered alive | _ => false end.

Theorem no_warm_read_only eligible : prepare ReadOnly eligible = Untouched.
Proof. reflexivity. Qed.
Theorem no_exposure_on_startup_loss registered : expose registered false = false.
Proof. destruct registered; reflexivity. Qed.
Theorem guarded_is_not_physical_admission registered alive :
  first_install Guarded registered alive = false.
Proof. reflexivity. Qed.
Theorem first_install_has_live_registration w registered alive :
  first_install w registered alive = true -> w = Eligible /\ registered = true /\ alive = true.
Proof. destruct w, registered, alive; simpl; intuition discriminate. Qed.

Print Assumptions no_warm_read_only.
Print Assumptions no_exposure_on_startup_loss.
Print Assumptions guarded_is_not_physical_admission.
Print Assumptions first_install_has_live_registration.

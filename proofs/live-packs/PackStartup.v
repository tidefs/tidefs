(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.

(* The launcher prepares this worker dormant. Only the serving callback can
   release it; a startup refusal stops and joins the unreleased worker. The
   kernel's START_DEV result and release/acquire handoff are assumptions. *)
Inductive carrier := Starting | Serving | Refused.
Inductive gate := Waiting | Released | Closed.
Definition observe (c : carrier) (g : gate) : gate :=
  match g, c with
  | Waiting, Serving => Released
  | Waiting, Refused => Closed
  | _, _ => g
  end.
Definition can_stage g := match g with Released => true | _ => false end.

Theorem no_effect_before_serving : can_stage (observe Starting Waiting) = false.
Proof. reflexivity. Qed.

Theorem refused_attach_cannot_stage_or_mirror c :
  can_stage (observe c (observe Refused Waiting)) = false.
Proof. destruct c; reflexivity. Qed.

Theorem admitted_attach_releases_the_worker :
  can_stage (observe Serving Waiting) = true.
Proof. reflexivity. Qed.

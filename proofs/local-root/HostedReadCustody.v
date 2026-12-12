(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List.
Import ListNotations.

(* One Pool generation credit for a read dispatched to the host. A full
   status is generated after the worker drops its raw descriptors; a dead
   connection alone does not prove that condition. This models the local
   credit, not the separate import lock across Pool incarnations. *)
Inductive slot := Free | Awaiting | Retiring | Forfeited.
Inductive event := Post | ReplyDeadline | FullStatus | LostStatus.

Definition step s e :=
  match s, e with
  | Free, Post => Awaiting
  | Awaiting, ReplyDeadline => Retiring
  | Awaiting, FullStatus | Retiring, FullStatus => Free
  | Awaiting, LostStatus | Retiring, LostStatus => Forfeited
  | _, _ => s
  end.

Definition recyclable s := match s with Free => true | _ => false end.

Theorem timeout_does_not_release_the_pin :
  recyclable (step Awaiting ReplyDeadline) = false.
Proof. reflexivity. Qed.

Theorem timed_out_slot_accepts_no_second_job :
  step Retiring Post = Retiring.
Proof. reflexivity. Qed.

Theorem complete_reply_rearms_a_timed_out_slot :
  step (step (step Awaiting ReplyDeadline) FullStatus) Post = Awaiting.
Proof. reflexivity. Qed.

Theorem no_reuse_without_full_status s es :
  recyclable s = false -> ~ In FullStatus es ->
  recyclable (fold_left step es s) = false.
Proof.
  revert s. induction es as [|e es IH]; intros s Hpin Hno; [exact Hpin|].
  simpl in *. apply IH; [|tauto].
  destruct s, e; simpl in *; try reflexivity; try discriminate; exfalso; auto.
Qed.

Theorem lost_status_keeps_the_pin_until_owner_reopen es :
  fold_left step es Forfeited = Forfeited.
Proof. induction es as [|e es IH]; [reflexivity|]. destruct e; exact IH. Qed.

Print Assumptions no_reuse_without_full_status.
Print Assumptions lost_status_keeps_the_pin_until_owner_reopen.

(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List.
Import ListNotations.

Section Live.
Context {File : Type}.
Variable preceding pending : File.
Variable inode : nat.

(* The previous checkpoint proof supplies equality between the acknowledged
   overlay and the staged root. This model tracks selection and the one
   in-flight write at the serialization point, not storage I/O behavior.
   Fenced leaves the acknowledged prefix unchanged; an ambiguous lower
   failure during append may still leave an unacknowledged head on disk. *)
Inductive Phase := Full | Staged | Sealed | Reattached | Published | Fenced.
Definition acknowledged (p : Phase) : File :=
  match p with Published => pending | _ => preceding end.
Definition may_reply_ok (p : Phase) : bool :=
  match p with Published => true | _ => false end.
Definition may_retry (p : Phase) : bool :=
  match p with Fenced => false | _ => true end.
Definition lookup (_ : Phase) : nat := inode.

Inductive Step : Phase -> Phase -> Prop :=
| prepare : Step Full Staged
| refuse_before_change : Step Full Full
| select : Step Staged Sealed
| reattach : Step Sealed Reattached
| append : Step Reattached Published
| fail_stage : Step Staged Fenced
| fail_reattach : Step Sealed Fenced
| fail_append : Step Reattached Fenced.

Theorem no_new_write_in_acknowledged_prefix_before_ack p :
  may_reply_ok p = false -> acknowledged p = preceding.
Proof. destruct p; simpl; congruence. Qed.

Theorem ack_requires_append_from_reattached p q :
  Step p q -> may_reply_ok q = true -> p = Reattached /\ q = Published.
Proof. intros H. destruct H; simpl; intros E; try discriminate. split; reflexivity. Qed.

Theorem fence_stops_writer_and_keeps_acknowledged_prefix p :
  Step p Fenced -> may_retry Fenced = false /\ acknowledged Fenced = preceding.
Proof. intros _. split; reflexivity. Qed.

Theorem checkpoint_does_not_replace_mounted_inode p q :
  Step p q -> lookup p = lookup q.
Proof. intros _. reflexivity. Qed.
End Live.

Print Assumptions no_new_write_in_acknowledged_prefix_before_ack.
Print Assumptions ack_requires_append_from_reattached.
Print Assumptions fence_stops_writer_and_keeps_acknowledged_prefix.
Print Assumptions checkpoint_does_not_replace_mounted_inode.

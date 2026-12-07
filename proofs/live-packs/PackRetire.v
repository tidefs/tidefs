(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Bool Lia PeanoNat Strings.String.
Import ListNotations.
(* Each acquired handle names one pack incarnation. Only the last release can
   enqueue it; a queued candidate cannot resurrect or vend another handle. *)
Inductive life := Live (extra:nat) | Queued | Unlinked | Synced.
Inductive step : life -> life -> Prop :=
| pin n : step (Live n) (Live (S n))
| release n : step (Live (S n)) (Live n)
| last : step (Live 0) Queued
| unlink : step Queued Unlinked
| sync : step Unlinked Synced
| retry_sync : step Unlinked Unlinked.
Definition handles s := match s with Live n=>S n|_=>0 end.
Theorem no_unlink_while_pinned s : step s Unlinked -> handles s=0.
Proof. intro H;inversion H;reflexivity. Qed.
Theorem after_unlink_no_reunlink s : step Unlinked s -> s=Synced \/ s=Unlinked.
Proof. intro H;inversion H;auto. Qed.
Inductive check := SameInode | SoleLink | ExactSize | HeaderIdentity.
Definition required := [SameInode;SoleLink;ExactSize;HeaderIdentity].
Definition allowed (holds:check->bool) := forallb holds required.
Theorem exact_unlink holds : allowed holds=true <-> forall c,holds c=true.
Proof. unfold allowed;rewrite forallb_forall;split;intros H c;[ apply H;destruct c;simpl;auto | intros Hin;apply H ]. Qed.
(* Original fd stays live through the cut; creator identity, exclusive local
   directory custody, Arc last-drop semantics and syscall results are trusted. *)
Local Open Scope string_scope.
Definition rustcheck c := match c with SameInode=>"same"|SoleLink=>"sole"|ExactSize=>"exact"|HeaderIdentity=>"header_ok()?" end.
Definition guard := concat " && " (map rustcheck required).
Set Printing Width 1000000.
Redirect "pack_unlink_guard" Eval vm_compute in guard.

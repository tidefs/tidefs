(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Import ListNotations.

(* One Pool member under the exclusive publication owner. Footprints include
   the successful record and barrier costs that advance the append head.
   Preparing immutable dependencies leaves the checkpoint budget intact. *)
Definition payload_fits free payload publication recovery :=
  payload + publication + recovery <=? free.

Theorem admitted_payload_preserves_publication free payload publication recovery actual :
  payload_fits free payload publication recovery = true ->
  actual <= payload -> publication + recovery <= free - actual.
Proof. unfold payload_fits. rewrite Nat.leb_le. lia. Qed.

(* Immutable metadata/semantic objects do not move the selected root. The
   existing checkpoint changes only at final publication. Failed preflight
   predicts neither media errors nor the outcome of an attempted barrier. *)
Record member_plan := {
  free_bytes : nat;
  preparation : nat;
  checkpoint : nat;
  recovery : nat
}.

Definition valid_plan m := payload_fits (free_bytes m) (preparation m)
  (checkpoint m) (recovery m).

Definition admitted := forallb valid_plan.

Theorem admitted_keeps_each_checkpoint plans m preparation_spent :
  admitted plans = true -> In m plans -> preparation_spent <= preparation m ->
  checkpoint m + recovery m <= free_bytes m - preparation_spent.
Proof.
  unfold admitted. rewrite forallb_forall. intros H Hin S.
  specialize (H m Hin). unfold valid_plan in H.
  eapply admitted_payload_preserves_publication; eassumption.
Qed.

Definition try_plan (current successor : nat) plans :=
  if admitted plans then successor else current.

Theorem insufficient_member_cannot_install_successor plans m current successor :
  In m plans -> free_bytes m < preparation m + checkpoint m + recovery m ->
  try_plan current successor plans = current.
Proof.
  unfold try_plan. intros Hin H. destruct (admitted plans) eqn:E; [|reflexivity].
  pose proof (admitted_keeps_each_checkpoint plans m (preparation m) E Hin (Nat.le_refl _)).
  unfold admitted in E. rewrite forallb_forall in E. specialize (E m Hin).
  unfold valid_plan, payload_fits in E. apply Nat.leb_le in E. lia.
Qed.

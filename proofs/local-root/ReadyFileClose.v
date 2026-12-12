(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List.
Import ListNotations.

(* One sealed group on one local Pool. Versions include the dataset and
   inode incarnation. Exact observations come from the strict Pool seal,
   not from the transport or mere completion of a member syscall. *)
Section Close.
Context {version : Type}.
Variable version_eq : forall x y : version, {x = y} + {x <> y}.

Inductive seal (selected : list version) :=
| CleanRefusal
| Uncertain
| Verified (observed : list version)
    (exact : forall v, In v selected -> In v observed).

Inductive route := Ordinary | FailAndFence | FinishClose.

Definition route_close selected (outcome : seal selected) v : route :=
  match outcome with
  | CleanRefusal _ => Ordinary
  | Uncertain _ => FailAndFence
  | Verified _ _ _ =>
      if in_dec version_eq v selected then FinishClose else Ordinary
  end.

(* This is owner-side finalization of a sealed file, not the FUSE reply.
   If later reply delivery fails, the already finalized file stays finalized. *)
Definition group_retires selected (outcome : seal selected) v finished :=
  match route_close selected outcome v with
  | FinishClose => finished
  | _ => false
  end.

Definition remaining selected (outcome : seal selected) finished pending :=
  filter (fun v => negb (group_retires selected outcome v (finished v))) pending.

Theorem clean_refusal_uses_individual_close selected v :
  route_close selected (CleanRefusal selected) v = Ordinary.
Proof. reflexivity. Qed.

Theorem uncertain_group_never_retries_inline selected v :
  route_close selected (Uncertain selected) v = FailAndFence.
Proof. reflexivity. Qed.

Theorem failed_group_keeps_overlays_and_claims selected
    (outcome : seal selected) finished pending :
  (outcome = CleanRefusal selected \/ outcome = Uncertain selected) ->
  remaining selected outcome finished pending = pending.
Proof.
  unfold remaining.
  intros [-> | ->]; change (filter (fun _ : version => true) pending = pending);
    induction pending as [|v rest IH]; simpl; try reflexivity; now f_equal.
Qed.

Theorem group_completion_requires_exact_observation selected observed exact v finished :
  group_retires selected (Verified selected observed exact) v finished = true ->
  In v selected /\ In v observed /\ finished = true.
Proof.
  unfold group_retires, route_close.
  destruct (in_dec version_eq v selected) as [Member | Missing];
    [intro Done; exact (conj Member (conj (exact v Member) Done)) | discriminate].
Qed.

Theorem unselected_close_keeps_ordinary_path selected observed exact v :
  ~ In v selected -> route_close selected (Verified selected observed exact) v = Ordinary.
Proof.
  intro Missing. unfold route_close.
  destruct (in_dec version_eq v selected); [contradiction | reflexivity].
Qed.

Theorem a_failed_close_keeps_its_own_claim selected outcome finished pending v :
  In v pending -> finished v = false ->
  In v (remaining selected outcome finished pending).
Proof.
  intros Present Failed. apply filter_In. split; [exact Present |].
  unfold group_retires. rewrite Failed.
  destruct (route_close selected outcome v); reflexivity.
Qed.

(* Recheck the single-use witness after any earlier close or checkpoint.
   A stale witness gives no authority; the original close inspects live state. *)
Definition live_completion (owner_open same_image same_birth : bool) : route :=
  if owner_open then
    if andb same_image same_birth then FinishClose else Ordinary
  else FailAndFence.

Theorem live_completion_requires_current_image_and_birth o i b :
  live_completion o i b = FinishClose -> o = true /\ i = true /\ b = true.
Proof. destruct o, i, b; simpl; intuition discriminate. Qed.

Theorem earlier_fence_discards_later_completion i b :
  live_completion false i b = FailAndFence.
Proof. reflexivity. Qed.

End Close.

Print Assumptions clean_refusal_uses_individual_close.
Print Assumptions uncertain_group_never_retries_inline.
Print Assumptions failed_group_keeps_overlays_and_claims.
Print Assumptions group_completion_requires_exact_observation.
Print Assumptions unselected_close_keeps_ordinary_path.
Print Assumptions a_failed_close_keeps_its_own_claim.
Print Assumptions live_completion_requires_current_image_and_birth.
Print Assumptions earlier_fence_discards_later_completion.

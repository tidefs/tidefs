(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool Lia.
Require Import HostExecutorCompletion HostExecutorLaneBudget.

(* One already budgeted slot. Pre-authorization messages carry no payload
   or rights. One use names an exact owner and slot generation. The caller
   supplies proof of quiescence from the actual transport/provider. *)
Inductive phase := Unused | Granted | Attached | Executing | ResultHeld.
Record use_state := Use {
  position : phase;
  use_ticket : ticket;
  ceiling : nat;
  attached_bytes : nat;
}.

Definition well_funded s := attached_bytes s <= ceiling s.
Definition charge_of s :=
  match position s with Unused => Charge 0 0 | _ => Charge 1 (ceiling s) end.

Definition grant s k limit authenticated reserved :=
  match position s with
  | Unused =>
      if authenticated && reserved && (generation k =? generation (use_ticket s))
      then Use Granted k limit 0 else s
  | _ => s
  end.

Definition attach s k length immutable :=
  match position s with
  | Granted =>
      if same_ticket (use_ticket s) k && immutable && (length <=? ceiling s)
      then Use Attached k (ceiling s) length else s
  | _ => s
  end.

Definition post s k :=
  match position s with
  | Attached =>
      if same_ticket (use_ticket s) k
      then Use Executing k (ceiling s) (attached_bytes s) else s
  | _ => s
  end.

Definition finish_use s k provider_released :=
  match position s with
  | Executing =>
      if same_ticket (use_ticket s) k && provider_released
      then Use ResultHeld k (ceiling s) (attached_bytes s) else s
  | _ => s
  end.

(* Account for discarded input and queued rights as well as result buffers.
   An uncertain post cannot be treated as an unposted attachment. A timeout,
   cancellation or owner loss is not evidence that the endpoint has drained. *)
Definition release s k endpoint_drained consumed_or_discarded :=
  match position s with
  | Granted | Attached | ResultHeld =>
      if same_ticket (use_ticket s) k && endpoint_drained && consumed_or_discarded
      then Use Unused (Ticket (pool k) (owner k) (S (generation k))) 0 0 else s
  | _ => s
  end.

Theorem no_attachment_before_grant s k n seal :
  position s = Unused -> attach s k n seal = s.
Proof. unfold attach. now intros ->. Qed.

Theorem no_grant_without_credit s k width auth : grant s k width auth false = s.
Proof. unfold grant. destruct (position s), auth; reflexivity. Qed.

Theorem no_grant_without_authentication s k width reserved : grant s k width false reserved = s.
Proof. unfold grant. now destruct (position s). Qed.

Theorem no_post_without_exact_attachment s k :
  position s <> Attached \/ use_ticket s <> k -> post s k = s.
Proof.
  unfold post. intros [Phase | Exact]; destruct (position s); try reflexivity.
  - contradiction.
  - destruct (same_ticket (use_ticket s) k) eqn:E; [|reflexivity].
    now apply same_ticket_exact in E.
Qed.

Theorem attached_offer_cannot_exceed_its_charge s k n seal :
  well_funded s -> well_funded (attach s k n seal).
Proof.
  unfold well_funded, attach. intros Safe. destruct (position s); try exact Safe.
  destruct (_ && _ && _) eqn:E; [|exact Safe].
  apply andb_true_iff in E. destruct E as [_ Limit]. now apply Nat.leb_le in Limit.
Qed.

Theorem exact_attachment_preserves_charge s k n seal :
  charge_of (attach s k n seal) = charge_of s.
Proof.
  destruct s as [p current limit length]. destruct p; cbn [attach charge_of position use_ticket ceiling];
    try reflexivity. now destruct (same_ticket current k && seal && (n <=? limit)).
Qed.

Theorem stale_completion_and_release_do_not_change_slot s k provider drain consumed :
  use_ticket s <> k ->
  finish_use s k provider = s /\ release s k drain consumed = s.
Proof.
  intros Different.
  assert (F : same_ticket (use_ticket s) k = false).
  { destruct (same_ticket (use_ticket s) k) eqn:S; [|reflexivity].
    now apply same_ticket_exact in S. }
  unfold finish_use, release. destruct (position s); try rewrite F; auto.
Qed.

Theorem provider_result_keeps_charge_until_consumption s k :
  charge_of (finish_use s k true) = charge_of s /\
  release (finish_use s k true) k true false = finish_use s k true.
Proof.
  split.
  - destruct s as [p current limit length]. destruct p;
      cbn [finish_use charge_of position use_ticket ceiling attached_bytes]; try reflexivity.
    now destruct (same_ticket current k).
  - generalize (finish_use s k true) as result. intro result.
    unfold release. destruct (position result), (same_ticket (use_ticket result) k); reflexivity.
Qed.

Theorem neither_cancellation_nor_owner_exit_reclaims_execution s k drain consumed :
  position s = Executing -> release s k drain consumed = s.
Proof. unfold release. now intros ->. Qed.

Theorem undrained_transport_keeps_charge s k consumed : release s k false consumed = s.
Proof.
  unfold release. destruct (position s), (same_ticket (use_ticket s) k); reflexivity.
Qed.

Theorem release_advances_generation_before_another_grant s k :
  position s = ResultHeld -> use_ticket s = k ->
  let after := release s k true true in
  position after = Unused /\ generation (use_ticket after) = S (generation k) /\
  forall n, grant after k n true true = after.
Proof.
  intros Phase Exact. unfold release. rewrite Phase, Exact.
  assert (E : same_ticket k k = true) by now apply same_ticket_exact.
  rewrite E. cbn [andb grant position use_ticket generation].
  split; [reflexivity |]. split; [reflexivity |]. intros n.
  assert (F : (generation k =? S (generation k)) = false) by (apply Nat.eqb_neq; lia).
  now rewrite F.
Qed.

Print Assumptions no_attachment_before_grant.
Print Assumptions no_grant_without_credit.
Print Assumptions no_grant_without_authentication.
Print Assumptions no_post_without_exact_attachment.
Print Assumptions attached_offer_cannot_exceed_its_charge.
Print Assumptions exact_attachment_preserves_charge.
Print Assumptions stale_completion_and_release_do_not_change_slot.
Print Assumptions provider_result_keeps_charge_until_consumption.
Print Assumptions neither_cancellation_nor_owner_exit_reclaims_execution.
Print Assumptions undrained_transport_keeps_charge.
Print Assumptions release_advances_generation_before_another_grant.

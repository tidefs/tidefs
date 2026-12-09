(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool List.
Import ListNotations.

(* Ordinary immutable Data keys on one settled direct two-member mirror.
   An observed slot is the index result for this exact key, not decoded
   media. An indexed slot counts as occupied even if it is corrupt. When
   the inventory is eligible, ordinary strict lookup cannot discover an
   unindexed copy; recovery, special selector keys and store replicas
   are excluded. This correspondence is a requirement on the carrier. *)
Record slots := {
  payload : bool;
  receipt : bool;
}.

Definition empty_member (s : slots) := negb (payload s || receipt s).
Definition vacant eligible handoff left right :=
  eligible && negb handoff && empty_member left && empty_member right.

Theorem vacant_requires_both_exact_slots eligible handoff left right :
  vacant eligible handoff left right = true ->
  eligible = true /\ handoff = false /\
  payload left = false /\ receipt left = false /\
  payload right = false /\ receipt right = false.
Proof.
  unfold vacant, empty_member.
  destruct eligible, handoff, left as [[] []], right as [[] []];
    simpl; intuition discriminate.
Qed.

Section Copy.
Context {Key Error Root : Type}.
Variable manifest : Key.
Variable leaves : list Key.
Variable eligible : bool.
Variable handoff : Key -> bool.
Variables left right : Key -> slots.
Definition destinations := manifest :: leaves.
Definition virgin := forallb (fun k => vacant eligible (handoff k) (left k) (right k)) destinations.

(* The same exclusive writer retains both inventories through staging.
   Batching is attempted only for wholly vacant intended destinations;
   otherwise use existing serial admission before preparing leaf payloads.
   The selecting root changes only after exact sealing and publication.
   Failure of the batch never invokes the serial writer. *)
Variables serial seal : Error + unit.
(* Do not infer the on-disk root from an error after this invocation. The
   existing publisher can return an uncertain selection that needs recovery. *)
Variable publish : Error + Root.
Inductive result := RefusedBeforeRoot (e : Error) | PublicationReturned (reply : Error + Root).

Definition finish (stage : Error + unit) : result :=
  match stage with
  | inl e => RefusedBeforeRoot e
  | inr tt => PublicationReturned publish
  end.

Definition run := if virgin then finish seal else finish serial.

Theorem staging_observes_no_existing_destination_slot k :
  virgin = true -> In k destinations ->
  eligible = true /\ handoff k = false /\
  payload (left k) = false /\ receipt (left k) = false /\
  payload (right k) = false /\ receipt (right k) = false.
Proof.
  intros V K. apply forallb_forall with (x := k) in V; [|exact K].
  now apply vacant_requires_both_exact_slots in V.
Qed.

Theorem prior_partial_attempt_uses_serial k :
  In k destinations ->
  (handoff k = true \/ payload (left k) = true \/ receipt (left k) = true \/
   payload (right k) = true \/ receipt (right k) = true) ->
  run = finish serial.
Proof.
  intros K Occupied. unfold run. destruct virgin eqn:V; [|reflexivity].
  destruct (staging_observes_no_existing_destination_slot k V K)
    as [_ [H [LP [LR [RP RR]]]]].
  rewrite H, LP, LR, RP, RR in Occupied.
  destruct Occupied as [F|[F|[F|[F|F]]]]; discriminate.
Qed.

Theorem failed_batch_returns_error_without_retry e :
  virgin = true -> seal = inl e -> run = RefusedBeforeRoot e.
Proof. intros V F. unfold run, finish. now rewrite V, F. Qed.

Theorem successful_batch_still_needs_selecting_root reply :
  virgin = true -> run = PublicationReturned reply ->
  seal = inr tt /\ publish = reply.
Proof.
  intros V R. unfold run, finish in R. rewrite V in R.
  destruct seal as [e|[]]; [discriminate|].
  inversion R. auto.
Qed.
End Copy.

Print Assumptions vacant_requires_both_exact_slots.
Print Assumptions staging_observes_no_existing_destination_slot.
Print Assumptions prior_partial_attempt_uses_serial.
Print Assumptions failed_batch_returns_error_without_retry.
Print Assumptions successful_batch_still_needs_selecting_root.

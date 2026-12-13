(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Bool.Bool.

(* CLI locality is checked before accepting a handoff. A local context is
   necessary but does not confer authority over a peer or Pool. *)
Definition may_acquire_pool (local_context peer_bound : bool) : bool :=
  local_context && peer_bound.

Theorem pool_claim_requires_local_context_and_bound_peer local_context peer_bound :
  may_acquire_pool local_context peer_bound = true ->
  local_context = true /\ peer_bound = true.
Proof. apply andb_true_iff. Qed.

Print Assumptions pool_claim_requires_local_context_and_bound_peer.

(* The supervisor chooses a fixed persona and a named filesystem. The
   admitted Pool owner supplies the exact dataset and inherited policy.
   Wire parsing, memory bounds and Pool durability are separate premises. *)
Record Identity := identity { uid : nat; gid : nat }.
Record Claim := claim { target : nat; persona : Identity; readonly : bool }.
Record Credential := credential { caller : Identity; guest_pid : nat }.

Definition admit (c : Claim) (presented : Credential) (mutation : bool)
    : option Identity :=
  if Nat.eqb (uid (persona c)) (uid (caller presented)) &&
     Nat.eqb (gid (persona c)) (gid (caller presented)) &&
     negb (mutation && readonly c)
  then Some (persona c) else None.

Theorem no_guest_pid_authority c id p q mutation :
  admit c (credential id p) mutation = admit c (credential id q) mutation.
Proof. reflexivity. Qed.

Theorem authorized_persona c presented mutation id :
  admit c presented mutation = Some id ->
  id = persona c /\ uid id = uid (caller presented) /\ gid id = gid (caller presented).
Proof.
  unfold admit. destruct (_ && _) eqn:E; [| discriminate].
  intros H. inversion H; subst. apply andb_true_iff in E as (E & _).
  apply andb_true_iff in E as (U & G).
  now apply Nat.eqb_eq in U, G.
Qed.

Theorem readonly_refuses_mutation c presented :
  readonly c = true -> admit c presented true = None.
Proof. intros R. unfold admit. rewrite R. simpl. now rewrite andb_false_r. Qed.

Inductive Phase := Bound | Active | Drained | Detached.
Inductive Transition : Phase -> Phase -> Prop :=
| start : Transition Bound Active
| clean_stop : Transition Active Drained
| release : Transition Drained Detached.

Definition can_dispatch (phase : Phase) := phase = Active.

Theorem release_requires_drain phase : Transition phase Detached -> phase = Drained.
Proof. now inversion 1. Qed.

Theorem no_dispatch_after_drain : ~ can_dispatch Drained /\ ~ can_dispatch Detached.
Proof. unfold can_dispatch. split; discriminate. Qed.

Print Assumptions no_guest_pid_authority.
Print Assumptions authorized_persona.
Print Assumptions readonly_refuses_mutation.
Print Assumptions release_requires_drain.
Print Assumptions no_dispatch_after_drain.

Inductive RequestKind := Ordinary | Forget.
Inductive Completion := NoReply | Partial | Exact (written : nat).
Inductive Publish : RequestKind -> nat -> Completion -> nat -> Prop :=
| publish_ordinary : forall cap written, 16 <= written -> written <= cap ->
    Publish Ordinary cap (Exact written) written
| publish_forget : Publish Forget 0 NoReply 0.

Theorem no_partial_completion kind cap used : ~ Publish kind cap Partial used.
Proof. now inversion 1. Qed.

Theorem ordinary_completion_needs_a_full_bounded_reply cap completion used :
  Publish Ordinary cap completion used ->
  completion = Exact used /\ 16 <= used /\ used <= cap.
Proof. now inversion 1. Qed.

Theorem forget_retires_zero_bytes cap completion used :
  Publish Forget cap completion used -> cap = 0 /\ completion = NoReply /\ used = 0.
Proof. now inversion 1. Qed.

Print Assumptions no_partial_completion.
Print Assumptions ordinary_completion_needs_a_full_bounded_reply.
Print Assumptions forget_retires_zero_bytes.

(* Queue shutdown and storage close supply independent facts. A connection
   disappearing cannot substitute for either. Recovery relinquishes custody
   with the existing labels, whether the failure occurred before or after a
   cursor response. *)
Record ExitEvidence := exit_evidence {
  guest_destroyed : bool;
  hiprio_cursor_sent : bool;
  request_cursor_sent : bool;
  local_mapping_released : bool;
  storage_closed : bool;
  publication_uncertain : bool
}.

Definition may_export (e : ExitEvidence) : bool :=
  guest_destroyed e && hiprio_cursor_sent e && request_cursor_sent e &&
  local_mapping_released e && storage_closed e && negb (publication_uncertain e).

Theorem export_needs_both_cursors_and_released_mapping e :
  may_export e = true -> hiprio_cursor_sent e = true /\
  request_cursor_sent e = true /\ local_mapping_released e = true.
Proof.
  unfold may_export. intros H. repeat rewrite andb_true_iff in H. tauto.
Qed.

Theorem export_needs_successful_storage_close e :
  may_export e = true -> storage_closed e = true /\ publication_uncertain e = false.
Proof.
  unfold may_export. intros H. repeat rewrite andb_true_iff in H.
  destruct H as ((_ & Close) & Certain). split; auto. now apply negb_true_iff in Certain.
Qed.

Theorem disconnected_without_destroy_never_exports e :
  guest_destroyed e = false -> may_export e = false.
Proof. unfold may_export. intros H. now rewrite H. Qed.

Print Assumptions export_needs_both_cursors_and_released_mapping.
Print Assumptions export_needs_successful_storage_close.
Print Assumptions disconnected_without_destroy_never_exports.

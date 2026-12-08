(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Bool.Bool.

(* The owner assigns this ticket to one exact accepted prefix plus its
   namespace dependencies and failure policy. Tokens stand for evidence;
   the model does not derive crash recovery or prove media ordering. *)
Record ticket := Ticket {
  owner_epoch : nat;
  operation : nat;
  cut : nat;
  policy_revision : nat;
}.

Definition ticket_eq (a b : ticket) : {a = b} + {a <> b}.
Proof. decide equality; apply Nat.eq_dec. Defined.

Inductive floor := Live | CloseMaterialized | Recoverable | FinalLayout.

Record checks := Checks {
  visible : bool;
  close_checked : bool;
  recovery_checked : bool;
  layout_selected : bool;
}.

Inductive evidence :=
  | Pending
  | Refused
  | Uncertain
  | Proven (effect : ticket) (achieved : checks).

(* The close result is separate from durable recovery: a receipt for the
   accepted state cannot substitute for the close's own error checks. *)
Definition satisfies requested achieved :=
  (visible achieved &&
    match requested with
    | Live => true
    | CloseMaterialized => close_checked achieved
    | Recoverable => recovery_checked achieved
    | FinalLayout => recovery_checked achieved && layout_selected achieved
    end)%bool.

Definition acknowledges (requested : floor) (expected : ticket) (actual : evidence) :=
  match actual with
  | Proven effect achieved =>
      if ticket_eq expected effect then satisfies requested achieved else false
  | _ => false
  end.

Theorem no_reply_for_pending_refused_or_uncertain requested expected :
  acknowledges requested expected Pending = false /\
  acknowledges requested expected Refused = false /\
  acknowledges requested expected Uncertain = false.
Proof. repeat split; reflexivity. Qed.

Theorem success_binds_exact_ticket_and_floor requested expected actual :
  acknowledges requested expected actual = true ->
  exists achieved, actual = Proven expected achieved /\ satisfies requested achieved = true.
Proof.
  destruct actual as [| | |effect achieved]; try discriminate.
  cbn [acknowledges]. destruct (ticket_eq expected effect) as [-> | Different];
    [|discriminate].
  intro Sufficient. exists achieved. split; [reflexivity | exact Sufficient].
Qed.

Theorem live_admission_cannot_answer_dirty_close expected :
  acknowledges CloseMaterialized expected (Proven expected (Checks true false false false)) = false.
Proof. cbn [acknowledges]. destruct (ticket_eq expected expected); reflexivity. Qed.

Theorem finished_close_alone_does_not_answer_sync expected :
  acknowledges Recoverable expected (Proven expected (Checks true true false false)) = false.
Proof. cbn [acknowledges]. destruct (ticket_eq expected expected); reflexivity. Qed.

Theorem recoverable_is_not_final_layout expected :
  acknowledges FinalLayout expected (Proven expected (Checks true true true false)) = false.
Proof. cbn [acknowledges]. destruct (ticket_eq expected expected); reflexivity. Qed.

Theorem later_incompatible_evidence_cannot_answer requested expected observed achieved :
  expected <> observed -> acknowledges requested expected (Proven observed achieved) = false.
Proof. intro H. cbn [acknowledges]. destruct (ticket_eq expected observed); congruence. Qed.

Theorem durable_state_does_not_substitute_for_the_close_check expected :
  acknowledges CloseMaterialized expected (Proven expected (Checks true false true true)) = false.
Proof. cbn [acknowledges]. destruct (ticket_eq expected expected); reflexivity. Qed.

Theorem final_layout_requires_recovery_as_well expected actual :
  acknowledges FinalLayout expected actual = true ->
  exists achieved, actual = Proven expected achieved /\
    recovery_checked achieved = true /\ layout_selected achieved = true.
Proof.
  intro A. apply success_binds_exact_ticket_and_floor in A as [achieved [Exact Sufficient]].
  cbn [satisfies] in Sufficient.
  apply andb_true_iff in Sufficient as [_ ChecksPassed].
  apply andb_true_iff in ChecksPassed as [Recovery Layout].
  now exists achieved.
Qed.

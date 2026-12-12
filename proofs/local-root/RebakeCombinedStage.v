(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool.

(* One fresh batch; the selected predecessor remains authoritative through
   staging. Owner identity and birth comparisons stand for exact checks,
   not a digest collision claim or a model of raw replay. *)
Record live := {
  authority : nat;
  next_generation : nat;
  reserved_through : nat;
}.
Record quote := { owner_and_capture : nat; leaf_generation : nat }.
Definition preview s := (s, {| owner_and_capture := authority s;
                               leaf_generation := next_generation s |}).

(* An intervening ordinary write can retain the capture but take the next
   receipt. No hold, reserve or automatic fresh quote is granted. *)
Definition ordinary_issue s :=
  {| authority := authority s; next_generation := S (next_generation s);
     reserved_through := reserved_through s |}.

Definition admit s q source_current fresh funded (rest : nat) :=
  (owner_and_capture q =? authority s) &&
  (leaf_generation q =? next_generation s) && (0 <? next_generation s) &&
  (next_generation s + rest <=? reserved_through s) &&
  source_current && fresh && funded.

Theorem preview_keeps_ordinary_issue s :
  ordinary_issue (fst (preview s)) = ordinary_issue s.
Proof. reflexivity. Qed.

Theorem admitted_generation_is_exact s q current fresh funded rest :
  admit s q current fresh funded rest = true ->
  owner_and_capture q = authority s /\
  leaf_generation q = next_generation s /\
  next_generation s + rest <= reserved_through s /\
  current = true /\ fresh = true /\ funded = true.
Proof.
  unfold admit. repeat rewrite andb_true_iff.
  rewrite !Nat.eqb_eq, Nat.leb_le. tauto.
Qed.

Theorem spent_quote_cannot_admit s source_current fresh funded rest :
  admit (ordinary_issue s) (snd (preview s)) source_current fresh funded rest = false.
Proof.
  destruct (admit (ordinary_issue s) (snd (preview s)) source_current fresh funded rest)
    eqn:H; [|reflexivity].
  apply admitted_generation_is_exact in H as [_ [H _]].
  change (next_generation s = S (next_generation s)) in H.
  exact (False_rect _ (Nat.neq_succ_diag_r _ H)).
Qed.

Inductive stage := Refused | Appending | CheckingTail | AwaitingBarrier
  | ReadingBack | Staged | Recover.
Definition start s q current fresh funded rest :=
  if admit s q current fresh funded rest then Appending else Refused.

(* Completion of each step is exact (including the verified stop and the
   full readback). Failure after issue does not permit retry or selection.
   No successful step changes a selected root. *)
Definition complete phase (exact : bool) :=
  match phase with
  | Appending => if exact then CheckingTail else Recover
  | CheckingTail => if exact then AwaitingBarrier else Recover
  | AwaitingBarrier => if exact then ReadingBack else Recover
  | ReadingBack => if exact then Staged else Recover
  | _ => phase
  end.

Definition successor_selectable phase fresh_validation :=
  match phase with Staged => fresh_validation | _ => false end.
Definition sealed_path p := complete (complete (complete (complete p true) true) true) true.

Theorem full_verified_seal_precedes_selection s q current fresh funded rest valid :
  successor_selectable (sealed_path (start s q current fresh funded rest)) valid = true ->
  admit s q current fresh funded rest = true /\ valid = true.
Proof.
  unfold start. destruct (admit s q current fresh funded rest); simpl; intuition discriminate.
Qed.

Theorem before_readback_no_selection valid :
  successor_selectable (complete (complete (complete Appending true) true) true) valid = false.
Proof. reflexivity. Qed.

Theorem any_failed_issued_step_requires_recovery p :
  p = Appending \/ p = CheckingTail \/ p = AwaitingBarrier \/ p = ReadingBack ->
  complete p false = Recover.
Proof. intros [-> | [-> | [-> | ->]]]; reflexivity. Qed.

Theorem uncertain_seal_has_no_retry_or_selection exact valid :
  complete Recover exact = Recover /\ successor_selectable Recover valid = false.
Proof. split; reflexivity. Qed.

Print Assumptions preview_keeps_ordinary_issue.
Print Assumptions spent_quote_cannot_admit.
Print Assumptions admitted_generation_is_exact.
Print Assumptions full_verified_seal_precedes_selection.
Print Assumptions before_readback_no_selection.
Print Assumptions any_failed_issued_step_requires_recovery.
Print Assumptions uncertain_seal_has_no_retry_or_selection.

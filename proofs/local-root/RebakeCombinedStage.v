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

Inductive stage := Refused | Appending | AwaitingBarrier | ReadingBack | Staged | Recover.
Definition start s q current fresh funded rest :=
  if admit s q current fresh funded rest then Appending else Refused.

(* The issued write already includes the zero stop header. A single exact
   read after the data barrier must validate both the prefix and that stop.
   No successful step changes a selected root. The I/O results are inputs. *)
Definition appended phase (exact : bool) :=
  match phase with Appending => if exact then AwaitingBarrier else Recover | _ => phase end.
Definition stabilized phase (exact : bool) :=
  match phase with AwaitingBarrier => if exact then ReadingBack else Recover | _ => phase end.
Definition observed phase (exact_prefix exact_stop : bool) :=
  match phase with ReadingBack => if exact_prefix && exact_stop then Staged else Recover | _ => phase end.

Definition successor_selectable phase fresh_validation :=
  match phase with Staged => fresh_validation | _ => false end.

Theorem full_verified_seal_precedes_selection s q current fresh funded rest write sync prefix stop valid :
  let phase := observed (stabilized (appended (start s q current fresh funded rest) write) sync) prefix stop in
  successor_selectable phase valid = true ->
  admit s q current fresh funded rest = true /\ write = true /\ sync = true /\
  prefix = true /\ stop = true /\ valid = true.
Proof.
  unfold start. destruct (admit s q current fresh funded rest), write, sync, prefix, stop;
    simpl; intuition discriminate.
Qed.

Theorem before_readback_no_selection valid :
  successor_selectable (stabilized (appended Appending true) true) valid = false.
Proof. reflexivity. Qed.

Theorem any_failed_issued_step_requires_recovery prefix stop :
  appended Appending false = Recover /\ stabilized AwaitingBarrier false = Recover /\
  observed ReadingBack false stop = Recover /\ observed ReadingBack prefix false = Recover.
Proof. destruct prefix; repeat split; reflexivity. Qed.

Theorem uncertain_seal_has_no_retry_or_selection exact prefix stop valid :
  observed (stabilized (appended Recover exact) exact) prefix stop = Recover /\
  successor_selectable Recover valid = false.
Proof. split; reflexivity. Qed.

Print Assumptions preview_keeps_ordinary_issue.
Print Assumptions spent_quote_cannot_admit.
Print Assumptions admitted_generation_is_exact.
Print Assumptions full_verified_seal_precedes_selection.
Print Assumptions before_readback_no_selection.
Print Assumptions any_failed_issued_step_requires_recovery.
Print Assumptions uncertain_seal_has_no_retry_or_selection.

(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Bool Arith Lia.
Import ListNotations.

(* One transition from an independently established predecessor. No stale
   generation, conflicting writer, or conflicting witness is admissible.
   Before issuing any decision, every member must have the durable prepare
   and a guard that cannot be observed as Clear. This is a proposed contract,
   not a claim about the existing raw selector format. *)
Inductive durable := Clear | Pending | Decided.
Inductive observation := Exact (state : durable) | Unknown.
Inductive answer := Old | New | Refuse.

Definition decided (d : durable) := match d with Decided => true | _ => false end.
Definition guarded (d : durable) := match d with Clear => false | _ => true end.
Definition exact_decision x := match x with Exact d => decided d | Unknown => false end.
Definition exact_clear x := match x with Exact Clear => true | _ => false end.
Definition exact_member x := match x with Exact _ => true | Unknown => false end.

(* One publication, no writer rollback. A new attempt starts only from a
   separately verified current tip, not by resetting these member states. *)
Inductive guarded_step : list durable -> list durable -> Prop :=
| write_guard head tail :
    guarded_step (head ++ Clear :: tail) (head ++ Pending :: tail)
| write_decision head tail :
    forallb guarded (head ++ Pending :: tail) = true ->
    guarded_step (head ++ Pending :: tail) (head ++ Decided :: tail).

Inductive ordered_publication (width : nat) : list durable -> Prop :=
| initial_cut : ordered_publication width (repeat Clear width)
| following_cut before after : ordered_publication width before ->
    guarded_step before after -> ordered_publication width after.

Theorem ordered_publication_guards_every_member_after_a_decision width ds :
  ordered_publication width ds ->
  existsb decided ds = true -> forallb guarded ds = true.
Proof.
  intro H. induction H as [|before after Prior IH Step].
  - assert (No : existsb decided (repeat Clear width) = false).
    { induction width; simpl; [reflexivity|exact IHwidth]. }
    now rewrite No.
  - destruct Step as [head tail | head tail Guard];
      rewrite ?existsb_app, ?forallb_app; cbn.
    + rewrite existsb_app in IH. cbn in IH. intro Decision.
      specialize (IH Decision). rewrite forallb_app in IH. cbn in IH.
      apply andb_true_iff in IH as [_ Impossible]. discriminate.
    + rewrite forallb_app in Guard. exact (fun _ => Guard).
Qed.

(* Omission removes an entry. A torn/unreadable entry stays Unknown. Neither
   operation makes an older, exact-looking slot a clean negative observation. *)
Inductive projection : list durable -> list observation -> Prop :=
| observe_nil : projection [] []
| observe_omit d ds os : projection ds os -> projection (d :: ds) os
| observe_torn d ds os : projection ds os -> projection (d :: ds) (Unknown :: os)
| observe_exact d ds os : projection ds os -> projection (d :: ds) (Exact d :: os).

Definition read_cut (width : nat) (scope_exact full : bool) (view : list observation) :=
  if scope_exact then
    if existsb exact_decision view then New
    else if full then
      if (length view =? width) && forallb exact_member view then Old else Refuse
    else match view with
      | [] => Refuse
      | _ => if forallb exact_clear view then Old else Refuse
    end
  else Refuse.

Lemma observed_decision_was_written ds os :
  projection ds os -> existsb exact_decision os = true -> existsb decided ds = true.
Proof.
  intro H. induction H; cbn; intros Seen; try discriminate.
  - apply orb_true_iff. right. now apply IHprojection.
  - apply orb_true_iff. right. now apply IHprojection.
  - apply orb_true_iff in Seen as [Here | Later]; apply orb_true_iff.
    + now left.
    + right. now apply IHprojection.
Qed.

Lemma observed_clear_excludes_all_guarded ds os :
  projection ds os -> forallb guarded ds = true -> existsb exact_clear os = false.
Proof.
  intro H. induction H; cbn; auto;
    intro G; apply andb_true_iff in G as [D R]; try now apply IHprojection.
  destruct d; simpl in *; try discriminate; auto.
Qed.

Lemma complete_exact_view_retains_every_decision ds os :
  projection ds os -> length os = length ds -> forallb exact_member os = true ->
  existsb exact_decision os = existsb decided ds.
Proof.
  intro H. induction H; simpl; intros Len ExactView.
  - reflexivity.
  - exfalso. assert (length os <= length ds) by (clear Len ExactView; induction H; simpl; lia).
    lia.
  - discriminate.
  - rewrite (IHprojection ltac:(lia) ExactView). reflexivity.
Qed.

Theorem interrupted_partial_decision_cannot_serve_the_wrong_root width ds os a :
  projection ds os -> length ds = width ->
  (existsb decided ds = true -> forallb guarded ds = true) ->
  read_cut width true false os = a ->
  (a = New -> existsb decided ds = true) /\
  (a = Old -> existsb decided ds = false).
Proof.
  intros P Len Guard <-. unfold read_cut.
  destruct (existsb exact_decision os) eqn:E.
  - split; [intros _; now apply (observed_decision_was_written _ _ P)|discriminate].
  - destruct os as [|o os]; [split; discriminate|].
    destruct (forallb exact_clear (o :: os)) eqn:C.
    + split; [discriminate|intros _].
      destruct (existsb decided ds) eqn:Decision; [|reflexivity].
      specialize (observed_clear_excludes_all_guarded _ _ P (Guard eq_refl)) as NoClear.
      simpl in C, NoClear. apply andb_true_iff in C as [ClearFirst _]. now rewrite ClearFirst in NoClear.
    + split; discriminate.
Qed.

Theorem complete_old_cut_requires_no_durable_decision width ds os :
  projection ds os -> length ds = width -> read_cut width true true os = Old ->
  existsb decided ds = false.
Proof.
  intros P Len. unfold read_cut. destruct (existsb exact_decision os) eqn:D; [discriminate|].
  destruct ((length os =? width) && forallb exact_member os) eqn:Checks; [|discriminate].
  apply andb_true_iff in Checks as [Count ExactView]. apply Nat.eqb_eq in Count.
  intros _. rewrite (complete_exact_view_retains_every_decision _ _ P ltac:(lia) ExactView) in D. exact D.
Qed.

Theorem full_and_partial_results_cannot_disagree width ds full_view partial_view :
  projection ds full_view -> projection ds partial_view -> length ds = width ->
  (existsb decided ds = true -> forallb guarded ds = true) ->
  read_cut width true true full_view <> Refuse ->
  read_cut width true false partial_view <> Refuse ->
  read_cut width true true full_view = read_cut width true false partial_view.
Proof.
  intros Full Partial Len Guard F P.
  pose proof (interrupted_partial_decision_cannot_serve_the_wrong_root width ds partial_view _
    Partial Len Guard eq_refl) as [PartialNew PartialOld].
  destruct (read_cut width true true full_view) eqn:FRead;
    destruct (read_cut width true false partial_view) eqn:PRead;
    try contradiction; try reflexivity.
  - specialize (PartialNew eq_refl).
    pose proof (complete_old_cut_requires_no_durable_decision width ds full_view Full Len FRead).
    congruence.
  - specialize (PartialOld eq_refl).
    unfold read_cut in FRead.
    destruct (existsb exact_decision full_view) eqn:Decision.
    + pose proof (observed_decision_was_written _ _ Full Decision). congruence.
    + destruct ((length full_view =? width) && forallb exact_member full_view); discriminate.
Qed.

Example verified_bytes_from_an_unresolved_scope_do_not_authorize_serving :
  read_cut 6 false false (Exact Decided :: repeat (Exact Pending) 3) = Refuse.
Proof. reflexivity. Qed.

(* Even a genuine old decision witness cannot speak for the next attempt.
   These views expose the same exact prior proof but the scopes differ. *)
Example a_prior_decision_is_not_proof_of_the_current_tip :
  read_cut 6 true false (Exact Decided :: repeat (Exact Clear) 3) = New /\
  read_cut 6 false false (Exact Decided :: repeat (Exact Clear) 3) = Refuse.
Proof. split; reflexivity. Qed.

Example interrupted_witness_can_refuse_a_subset_that_lost_the_decision :
  read_cut 6 true false (repeat (Exact Pending) 4) = Refuse /\
  read_cut 6 true true (Exact Decided :: repeat (Exact Pending) 5) = New.
Proof. split; reflexivity. Qed.

Example torn_decision_is_not_proof_of_old_even_on_the_full_roster :
  read_cut 6 true true (Unknown :: repeat (Exact Pending) 5) = Refuse.
Proof. reflexivity. Qed.

Example pending_only_full_view_can_prove_the_old_cut :
  read_cut 6 true true (repeat (Exact Pending) 6) = Old.
Proof. reflexivity. Qed.

Example a_guard_must_not_appear_clean_after_the_first_decision :
  read_cut 6 true false (repeat (Exact Clear) 4) = Old /\
  read_cut 6 true true (Exact Decided :: repeat (Exact Clear) 5) = New.
Proof. split; reflexivity. Qed.

(* Each lost decision copy consumes one unit, whether its member was
   omitted or the decision could not be verified. No torn evidence is
   counted as an acknowledgment or as a safe negative observation. *)
Fixpoint decision_copies ds :=
  match ds with [] => 0 | d :: rest => (if decided d then 1 else 0) + decision_copies rest end.
Inductive lose_decisions : list durable -> list observation -> nat -> Prop :=
| loss_nil : lose_decisions [] [] 0
| loss_exact d ds os n : lose_decisions ds os n ->
    lose_decisions (d :: ds) (Exact d :: os) n
| loss_omit d ds os n : lose_decisions ds os n ->
    lose_decisions (d :: ds) os ((if decided d then 1 else 0) + n)
| loss_unreadable d ds os n : lose_decisions ds os n ->
    lose_decisions (d :: ds) (Unknown :: os) ((if decided d then 1 else 0) + n).

Theorem no_visible_decision_spends_one_loss_per_copy ds os n :
  lose_decisions ds os n -> existsb exact_decision os = false -> decision_copies ds <= n.
Proof.
  intro H. induction H; cbn; auto; intros E;
    destruct (decided d) eqn:D; simpl in *; try discriminate; try lia;
    apply IHlose_decisions in E; lia.
Qed.

Theorem verified_ack_floor_survives_two_unavailable_copies ds os n width full :
  lose_decisions ds os n -> 3 <= decision_copies ds -> n <= 2 ->
  read_cut width true full os = New.
Proof.
  intros Loss Ack Budget. unfold read_cut. destruct (existsb exact_decision os) eqn:E; [reflexivity|].
  apply (no_visible_decision_spends_one_loss_per_copy _ _ _ Loss) in E. lia.
Qed.

Print Assumptions ordered_publication_guards_every_member_after_a_decision.
Print Assumptions interrupted_partial_decision_cannot_serve_the_wrong_root.
Print Assumptions complete_old_cut_requires_no_durable_decision.
Print Assumptions full_and_partial_results_cannot_disagree.
Print Assumptions verified_ack_floor_survives_two_unavailable_copies.

Module DrainedExport.
(* Separate from the interrupted-decision rule. A witness is minted only
   after complete strict selection and drain. A later writable lifetime
   starts above the durable reservation. Every new canonical decision must
   first advance the receipt ceiling on the entire pinned roster. Failed
   reservation may remove availability, never authorize new selection. *)
Record witness := { selected : nat; ceiling : nat }.
Record survivor := {
  sealed : option witness;
  observed_root : nat;
  observed_ceiling : nat;
  exact : bool;
}.
Definition agrees w s :=
  exact s && (observed_root s =? selected w) && (observed_ceiling s =? ceiling w).
Definition admit a b :=
  match sealed a, sealed b with
  | Some w, Some v =>
      if (selected w =? selected v) && (ceiling w =? ceiling v)
         && agrees w a && agrees w b then Some (selected w) else None
  | _, _ => None
  end.

(* If any new selection is durable, the previously sealed ceiling is
   strictly below the observable reservation on every original member.
   Incorrect reads are represented by inexact evidence, not an earlier
   readable ceiling. Authenticated media rollback is not modeled. *)
Definition later_decision (w : witness) (a b : survivor) :=
  (exact a = true -> ceiling w < observed_ceiling a) /\
  (exact b = true -> ceiling w < observed_ceiling b).

Theorem no_hidden_successor w a b :
  sealed a = Some w -> later_decision w a b -> admit a b = None.
Proof.
  intros A [L _]. unfold admit. rewrite A.
  destruct (sealed b) as [v|]; [|reflexivity].
  destruct (_ && _ && _ && _) eqn:E; [|reflexivity].
  apply andb_true_iff in E as [E _].
  apply andb_true_iff in E as [_ A0].
  unfold agrees in A0.
  apply andb_true_iff in A0 as [A0 C].
  apply andb_true_iff in A0 as [X _].
  apply Nat.eqb_eq in C. specialize (L X). lia.
Qed.

Theorem admit_exact_drained_export w a b :
  sealed a = Some w -> sealed b = Some w ->
  agrees w a = true -> agrees w b = true -> admit a b = Some (selected w).
Proof. intros A B C D. unfold admit. now rewrite A, B, C, D, !Nat.eqb_refl. Qed.

Theorem torn_or_missing_export_refuses a b :
  sealed a = None \/ sealed b = None \/ exact a = false \/ exact b = false ->
  admit a b = None.
Proof.
  unfold admit, agrees. intros [E|[E|[E|E]]]; rewrite E;
    destruct (sealed a), (sealed b); cbn; now rewrite ?andb_false_r.
Qed.

Print Assumptions no_hidden_successor.
Print Assumptions admit_exact_drained_export.
Print Assumptions torn_or_missing_export_refuses.
End DrainedExport.

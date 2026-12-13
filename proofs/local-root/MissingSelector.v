(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool.

(* Fixed local control roster of three. One exact parent, at most one exact
   direct successor and no later decision. Member states are VERIFIED facts
   after resolving the ordinary selectors, not bytes supplied by a caller.
   Closed requires positive evidence that this member is not armed. Every
   member must be armed before the first successor selection is possible. *)
Inductive state := Closed | Armed | Chosen.
Definition active s := match s with Chosen => true | _ => false end.
Definition ready s := match s with Closed => false | _ => true end.
Definition wins a b c := active a || active b || active c.
Definition possible a b c := negb (wins a b c) || (ready a && ready b && ready c).

(* One missing member. Distinguish an impossible observation, two possible
   cuts and a forced Pool choice. This grants no mutation authority. *)
Inductive evidence := Invalid | Either | Forced (successor : bool).
Definition classify a b :=
  if active a || active b then
    if ready a && ready b then Forced true else Invalid
  else if ready a && ready b then Either else Forced false.

Theorem classification_exact a b result :
  (exists c, possible a b c = true /\ wins a b c = result) <->
  classify a b = Forced result \/ classify a b = Either.
Proof.
  split.
  - intros [[] [P H]]; destruct a,b; simpl in *; subst; intuition discriminate.
  - destruct a,b,result; simpl; intros [E|E]; try discriminate;
      first [exists Closed; split; reflexivity | exists Chosen; split; reflexivity].
Qed.

Theorem no_total_election (read : state -> state -> bool) :
  ~ (forall a b c, possible a b c = true -> read a b = wins a b c).
Proof.
  intro R. pose proof (R Armed Armed Armed eq_refl) as P.
  pose proof (R Armed Armed Chosen eq_refl) as Q. discriminate (eq_trans (eq_sym P) Q).
Qed.

(* A Some identifier is the verified, readable closure of ONE named view,
   including access, identity, replay and policy, not just its payload hash.
   Unknown, unreadable or unverifiable means None. *)
Definition agree (x y : option nat) :=
  match x,y with
  | Some i, Some j => if i =? j then Some i else None
  | _,_ => None
  end.
Definition project a b (view : bool -> option nat) :=
  match classify a b with
  | Invalid => None
  | Forced s => view s
  | Either => agree (view false) (view true)
  end.

Lemma agree_exact x y v : agree x y = Some v <-> x = Some v /\ y = Some v.
Proof.
  destruct x as [i|], y as [j|]; simpl; try (split; intuition discriminate).
  destruct (i =? j) eqn:E.
  - apply Nat.eqb_eq in E. subst. tauto.
  - apply Nat.eqb_neq in E. split; [discriminate|]. intros [A B]. congruence.
Qed.
Theorem projection_exact a b view v :
  project a b view = Some v <->
  (exists c, possible a b c = true) /\
  (forall c, possible a b c = true -> view (wins a b c) = Some v).
Proof.
  unfold project. split.
  - intro H. destruct (classify a b) as [| |s] eqn:C; try discriminate.
    + apply agree_exact in H as [P Q]. split.
      * destruct (proj2 (classification_exact a b false) (or_intror C)) as [c [A _]]. eauto.
      * intros. destruct (wins a b c); assumption.
    + split.
      * destruct (proj2 (classification_exact a b s) (or_introl C)) as [c [A _]]. eauto.
      * intros c A. pose proof (proj1 (classification_exact a b (wins a b c))
          (ex_intro _ c (conj A eq_refl))) as D. destruct D; congruence.
  - intros [[c A] All].
    assert (V : forall s, classify a b = Forced s \/ classify a b = Either -> view s = Some v).
    { intros s D. destruct (proj2 (classification_exact a b s) D) as [d [P <-]]. auto. }
    pose proof (proj1 (classification_exact a b (wins a b c))
      (ex_intro _ c (conj A eq_refl))) as D.
    destruct (classify a b); [intuition discriminate|now apply agree_exact; split; apply V; auto|auto].
Qed.

Example isolated_sibling : project Armed Armed (fun _ => Some 7) = Some 7.
Proof. reflexivity. Qed.
Example changed_identity : project Armed Armed (fun s => Some (if s then 8 else 7)) = None.
Proof. reflexivity. Qed.
Example cannot_substitute_old : project Chosen Armed (fun s => if s then None else Some 7) = None.
Proof. reflexivity. Qed.

Print Assumptions classification_exact.
Print Assumptions no_total_election.
Print Assumptions projection_exact.

Module PrepareEvidence.
(* Attempt identities are scoped to one pinned roster and bind the exact
   parent and successor. A new attempt gets a fresh identity even for the
   same edge. Clear is a positive, authenticated no-pending record, not a
   missing witness. A torn copy either retains its value or is unreadable;
   restoring an older authentic sector is outside this fault model. *)
Inductive copy := Unreadable | Clear | Prepared (attempt : nat).
Definition normalize attempt primary secondary :=
  match primary, secondary with
  | Clear, Clear => Some Closed
  | Prepared i, Prepared j =>
      if (i =? attempt) && (j =? attempt) then Some Armed else None
  | _, _ => None
  end.

Theorem armed_requires_two_current_copies attempt primary secondary :
  normalize attempt primary secondary = Some Armed <->
  primary = Prepared attempt /\ secondary = Prepared attempt.
Proof.
  destruct primary as [| |i], secondary as [| |j]; simpl;
    try (split; intuition discriminate).
  destruct ((i =? attempt) && (j =? attempt)) eqn:E.
  - apply andb_true_iff in E as [I J]. apply Nat.eqb_eq in I, J.
    now subst.
  - split; [discriminate|]. intros [I J]. inversion I; inversion J; subst.
    now rewrite Nat.eqb_refl in E.
Qed.

(* Aborting requires a complete, verified no-selection observation after
   all earlier I/O has become terminal. None is not a negative result. *)
Definition may_clear terminal (a b c : option bool) :=
  terminal && match a, b, c with
              | Some false, Some false, Some false => true
              | _, _, _ => false
              end.

Theorem clear_requires_full_negative terminal a b c :
  may_clear terminal a b c = true <->
  terminal = true /\ a = Some false /\ b = Some false /\ c = Some false.
Proof.
  unfold may_clear. rewrite andb_true_iff. destruct a as [[]|], b as [[]|],
    c as [[]|]; simpl; intuition discriminate.
Qed.

Definition after_cut (intact : bool) value := if intact then value else Unreadable.

(* Once the member has durably armed both copies, a tear cannot turn the
   exact current prepare into Closed. Only a later authorized clear may
   write Clear. Selector verification remains independent of this check. *)
Lemma completed_prepare_survives_or_is_unknown attempt (p s : bool) :
  normalize attempt (after_cut p (Prepared attempt))
                    (after_cut s (Prepared attempt)) =
  if p && s then Some Armed else None.
Proof. destruct p, s; simpl; now rewrite ?Nat.eqb_refl. Qed.

Definition inspect a b :=
  match a, b with
  | Some x, Some y => classify x y
  | _, _ => Invalid
  end.

Theorem hidden_selection_never_looks_closed attempt (ap as_ bp bs : bool) :
  inspect
    (normalize attempt (after_cut ap (Prepared attempt)) (after_cut as_ (Prepared attempt)))
    (normalize attempt (after_cut bp (Prepared attempt)) (after_cut bs (Prepared attempt))) =
  if ap && as_ && bp && bs then Either else Invalid.
Proof. rewrite !completed_prepare_survives_or_is_unknown. now destruct ap, as_, bp, bs. Qed.

Example interrupted_prepare_is_not_closed :
  normalize 2 Clear (Prepared 2) = None.
Proof. reflexivity. Qed.

Theorem stale_attempt_cannot_arm_a_retry old fresh primary secondary :
  old <> fresh ->
  (primary = Prepared old \/ secondary = Prepared old) ->
  normalize fresh primary secondary = None.
Proof.
  intros Different Stale.
  destruct primary as [| |i], secondary as [| |j]; simpl in *;
    try reflexivity; try (intuition discriminate).
  destruct Stale as [H|H]; injection H as H; subst;
    apply Nat.eqb_neq in Different; now rewrite Different, ?andb_false_r.
Qed.
End PrepareEvidence.

Print Assumptions PrepareEvidence.armed_requires_two_current_copies.
Print Assumptions PrepareEvidence.clear_requires_full_negative.
Print Assumptions PrepareEvidence.hidden_selection_never_looks_closed.
Print Assumptions PrepareEvidence.stale_attempt_cannot_arm_a_retry.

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

(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Import ListNotations.

(* This is a cut through an ordered commitment, not a wire tree. A binding
   denotes exact scope (filesystem, role, interval) and immutable record
   identity (including its checked digest and receipt), not truncated keys.
   'load' supplies decoded bytes only after that exact binding is verified.
   The logical row below abstracts the entire ordered leaf content. Layout,
   absence, summaries, splits and credit for writing are separate checks. *)
Record binding := Bind { scope : nat; record_id : nat }.
Definition binding_eq a b := (scope a =? scope b) && (record_id a =? record_id b).
Lemma binding_eq_exact a b : binding_eq a b = true <-> a = b.
Proof.
  destruct a, b. unfold binding_eq; cbn. rewrite andb_true_iff, !Nat.eqb_eq.
  split; [intros [-> ->]|intro E; inversion E]; auto.
Qed.

Inductive page := Leaf (row : nat) | Branch (left right : binding).
Inductive cut := Keep (old : binding) | ReadLeaf (row : nat)
               | ReadBranch (left_ref : binding) (left : cut) (right_ref : binding) (right : cut).

(* A cursor is the confirmed raw publication identity: at least owner
   incarnation, Pool selection, witness, span, reservation and stop. A
   certificate from an uncertain or unverified publication is absent. *)
Record selected := Selected { cursor : nat; root : binding }.
Definition selection_eq a b := (cursor a =? cursor b) && binding_eq (root a) (root b).
Lemma selection_eq_exact a b : selection_eq a b = true <-> a = b.
Proof.
  destruct a, b. unfold selection_eq; cbn. rewrite andb_true_iff, Nat.eqb_eq, binding_eq_exact.
  split; [intros [-> ->]|intro E; inversion E]; auto.
Qed.

Fixpoint changed_refs (at_ref : binding) (p : cut) : list binding :=
  match p with
  | Keep _ => []
  | ReadLeaf _ => [at_ref]
  | ReadBranch l a r b => at_ref :: (changed_refs l a ++ changed_refs r b)
  end.

Fixpoint verify (keep : binding -> bool) (load : binding -> option page) at_ref p : bool :=
  match p with
  | Keep old => binding_eq at_ref old && keep old
  | ReadLeaf row => match load at_ref with Some (Leaf actual) => row =? actual | _ => false end
  | ReadBranch l a r b =>
      match load at_ref with
      | Some (Branch x y) =>
          binding_eq l x && binding_eq r y && verify keep load l a && verify keep load r b
      | _ => false
      end
  end.

Definition installed keep load credit want observed p : option selected :=
  match observed with
  | Some got =>
      if selection_eq want got && (length (changed_refs (root got) p) <=? credit) &&
         verify keep load (root got) p
      then Some got else None
  | None => None
  end.

(* Cold interpretation. The publisher or recovery builds 'load' from the
   selected index, not from candidate buffers. The bounded reader must
   agree with that interpretation on the changed nodes only. A retained read certificate
   is usable only under the verified same-owner frontier. In this model the
   caller must supply the justified invariant that every admitted retained
   binding has unchanged cold meaning under that selected index; 'keep'
   must not be a key-only cache. No policy for acquiring or repairing this
   invariant, and no claim that unread media is healthy. *)
Inductive cold (load : binding -> option page) : binding -> list nat -> Prop :=
| ColdLeaf r row : load r = Some (Leaf row) -> cold load r [row]
| ColdBranch r l t xs ys : load r = Some (Branch l t) ->
    cold load l xs -> cold load t ys -> cold load r (xs ++ ys).

(* Every changed node contributes at most one load. A Keep uses only the
   admission certificate and its exact edge, not its raw page. Results do
   not depend on the loader at any address outside the changed list. *)
Theorem verify_uses_only_changed_refs keep load other r p :
  (forall ref, In ref (changed_refs r p) -> load ref = other ref) ->
  verify keep load r p = verify keep other r p.
Proof.
  revert r. induction p as [old|row|l a IHl t b IHr]; intros r Equal; cbn in *.
  - reflexivity.
  - rewrite (Equal r) by now left. reflexivity.
  - rewrite (Equal r) by now left.
    destruct (other r) as [[actual|x y]|]; try reflexivity.
    rewrite IHl, IHr; [reflexivity| |]; intros ref InR; apply Equal; right;
      apply in_app_iff; auto.
Qed.

Section Soundness.
Variables keep : binding -> bool.
Variable cached_rows : binding -> list nat.
Variable load : binding -> option page.
Hypothesis carried : forall r, keep r = true -> cold load r (cached_rows r).

Fixpoint promised_rows (p : cut) : list nat :=
  match p with
  | Keep old => cached_rows old
  | ReadLeaf row => [row]
  | ReadBranch _ a _ b => promised_rows a ++ promised_rows b
  end.

Lemma verify_refines_cold at_ref p :
  verify keep load at_ref p = true -> cold load at_ref (promised_rows p).
Proof.
  revert at_ref. induction p as [old|row|l a IHl r b IHr]; intros at_ref; cbn.
  - rewrite andb_true_iff, binding_eq_exact. intros [-> K]; now apply carried.
  - destruct (load at_ref) as [[actual|x y]|] eqn:Read; try discriminate.
    rewrite Nat.eqb_eq. intros ->; now constructor.
  - destruct (load at_ref) as [[actual|x y]|] eqn:Read; try discriminate.
    rewrite !andb_true_iff, !binding_eq_exact. intros [[[L R] A] B]. subst x y.
    eapply ColdBranch; [exact Read|now apply IHl|now apply IHr].
Qed.

Theorem installed_needs_exact_readback readback credit want observed p result :
  (forall ref, In ref (changed_refs (root want) p) -> readback ref = load ref) ->
  installed keep readback credit want observed p = Some result ->
  observed = Some want /\ result = want /\ length (changed_refs (root want) p) <= credit /\
  cold load (root result) (promised_rows p).
Proof.
  intros ExactReads. unfold installed. destruct observed as [got|]; [|discriminate].
  destruct (_ && _ && _) eqn:Accepted; [|discriminate].
  apply andb_true_iff in Accepted as [G V]. apply andb_true_iff in G as [R B].
  apply selection_eq_exact in R; apply Nat.leb_le in B.
  subst got. intros [= <-]. repeat split; auto. apply verify_refines_cold.
  rewrite <- (verify_uses_only_changed_refs keep readback load (root want) p ExactReads).
  exact V.
Qed.
End Soundness.

Theorem uncertain_installs_no_successor keep load credit want p :
  installed keep load credit want None p = None.
Proof. reflexivity. Qed.

Definition old := Bind 7 11.
Definition newest := Bind 8 15.
Definition joined := Bind 9 18.
Definition plan := ReadBranch old (Keep old) newest (ReadLeaf 92).
Definition load_good r := if binding_eq r joined then Some (Branch old newest) else
                           if binding_eq r newest then Some (Leaf 92) else None.
Definition load_rebound r := if binding_eq r joined then Some (Branch (Bind 7 12) newest)
                              else load_good r.
Definition admitted r := binding_eq r old.
Definition expected := Selected 23 joined.

Example changed_pages_checked_without_reading_kept_page :
  load_good old = None /\ installed admitted load_good 2 expected (Some expected) plan = Some expected.
Proof. split; reflexivity. Qed.
Example same_interval_wrong_record_refuses :
  installed admitted load_rebound 2 expected (Some expected) plan = None.
Proof. reflexivity. Qed.
Example wrong_cursor_refuses_despite_exact_root :
  installed admitted load_good 2 expected (Some (Selected 24 joined)) plan = None.
Proof. reflexivity. Qed.
Example short_read_allowance_refuses :
  installed admitted load_good 1 expected (Some expected) plan = None.
Proof. reflexivity. Qed.

Example lost_changed_page_refuses :
  installed admitted (fun r => if binding_eq r newest then None else load_good r)
    2 expected (Some expected) plan = None.
Proof. reflexivity. Qed.

(* The retained binding is an identity, not a new successful observation
   of its selected bytes. A keep may represent the whole subtree below it.
   Check the freshness predicate for this installed view, not a cached
   value from planning. How a carrier obtains it is separate. *)
Fixpoint kept_refs (p : cut) : list binding :=
  match p with
  | Keep r => [r]
  | ReadLeaf _ => []
  | ReadBranch _ l _ r => kept_refs l ++ kept_refs r
  end.

Definition fresh_install fresh keep load credit want observed p :=
  if forallb fresh (kept_refs p) then installed keep load credit want observed p
  else None.

Theorem failed_kept_observation_prevents_install fresh keep load credit want observed p r :
  In r (kept_refs p) -> fresh r = false ->
  fresh_install fresh keep load credit want observed p = None.
Proof.
  intros Kept Failed. unfold fresh_install.
  destruct (forallb fresh (kept_refs p)) eqn:Checked; [|reflexivity].
  apply forallb_forall with (x := r) in Checked; [congruence|exact Kept].
Qed.

Theorem kept_identity_does_not_observe_media keep before after credit want observed p :
  (forall ref, In ref (changed_refs (root want) p) -> before ref = after ref) ->
  installed keep before credit want observed p = installed keep after credit want observed p.
Proof.
  intro Reads. unfold installed. destruct observed as [got|]; [|reflexivity].
  destruct (selection_eq want got) eqn:Selection; [|reflexivity].
  apply selection_eq_exact in Selection. subst got.
  rewrite (verify_uses_only_changed_refs keep before after (root want) p Reads).
  reflexivity.
Qed.

Example successful_plan_does_not_discharge_installed_check :
  let before := fun r => if binding_eq r old then Some (Leaf 81) else load_good r in
  let after := load_good in
  let fresh := fun load r => match load r with Some _ => true | None => false end in
  cold before joined [81; 92] /\
  ~ cold after joined [81; 92] /\
  installed admitted after 2 expected (Some expected) plan = Some expected /\
  fresh_install (fresh before) admitted before 2 expected (Some expected) plan = Some expected /\
  fresh_install (fresh after) admitted after 2 expected (Some expected) plan = None.
Proof.
  cbn. split.
  - change (cold (fun r => if binding_eq r old then Some (Leaf 81) else load_good r)
                 joined ([81] ++ [92])).
    econstructor; [reflexivity | constructor; reflexivity | constructor; reflexivity].
  - split.
    + intro C. inversion C as [r row At | r l t xs ys At L R]; subst.
      change (Some (Branch old newest) = Some (Branch l t)) in At.
      inversion At; subst.
      inversion L as [r row Missing | r a b us vs Missing A B]; discriminate Missing.
    + repeat split; reflexivity.
Qed.

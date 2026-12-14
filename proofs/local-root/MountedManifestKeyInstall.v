(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import Bool.Bool Lists.List Arith.PeanoNat.
Import ListNotations.

(* Key equality represents comparison of the entire physical ObjectKey.
   Position equality is local to the stable logical row space, not a byte
   offset. Only the authenticated predecessor supplies deleted bindings. *)
Definition binding := (nat * nat)%type.
Definition key (r : binding) := fst r.
Definition position (r : binding) := snd r.
Definition lookup (k : nat) (rows : list binding) : option nat :=
  option_map position (find (fun row => Nat.eqb k (key row)) rows).
Definition retained (removed : nat -> bool) (rows : list binding) :=
  filter (fun row => negb (removed (position row))) rows.

Lemma lookup_binding k rows p : lookup k rows = Some p -> In (k,p) rows.
Proof.
  unfold lookup. destruct (find _ _) as [[x y]|] eqn:E; try discriminate.
  simpl. intro H. inversion H; subst. apply find_some in E as [I K].
  apply Nat.eqb_eq in K. now subst.
Qed.

Lemma lookup_complete k rows p : NoDup (map key rows) ->
  In (k,p) rows -> lookup k rows = Some p.
Proof.
  unfold lookup. induction rows as [|[x y] rows IH]; cbn [find map In key fst]; [tauto|].
  intros U [E|I].
  - inversion E; subst. now rewrite Nat.eqb_refl.
  - inversion U as [|? ? Fresh Rest]; subst. destruct (Nat.eqb k x) eqn:B.
    + exfalso. apply Fresh. apply Nat.eqb_eq in B. subst x.
      exact (in_map key rows (k,p) I).
    + now apply IH.
Qed.

Definition eligible old removed k :=
  match lookup k old with
  | Some pos => removed pos = true
  | None => True
  end.

Lemma eligible_is_absent old removed k : NoDup (map key old) ->
  (eligible old removed k <-> ~ In k (map key (retained removed old))).
Proof.
  intro U. unfold eligible. split.
  - intros Gate Found. apply in_map_iff in Found as [[x p] [K InR]].
    simpl in K; subst x. apply filter_In in InR as [I R].
    rewrite (lookup_complete k old p U I) in Gate.
    simpl in R. now rewrite Gate in R.
  - intro Absent. destruct (lookup k old) as [p|] eqn:E; [|exact I].
    destruct (removed p) eqn:D; [reflexivity|]. exfalso. apply Absent.
    apply in_map_iff. exists (k,p). split; [reflexivity|].
    apply filter_In. split; [now apply lookup_binding|now simpl; rewrite D].
Qed.

Lemma retained_unique removed old : NoDup (map key old) ->
  NoDup (map key (retained removed old)).
Proof.
  induction old as [|r old IH]; simpl; [auto using NoDup_nil|].
  intros U; inversion U as [|? ? N T]; subst. unfold retained in *; simpl.
  destruct (negb (removed (position r))); [|now apply IH].
  simpl. constructor; [|now apply IH]. intro Edge. apply N.
  apply in_map_iff in Edge as [row [K E]]. apply in_map_iff. exists row.
  apply filter_In in E as [InOld _]. now split.
Qed.

Definition admissible old removed added := NoDup (map key added) /\
  forall k, In k (map key added) -> eligible old removed k.

Theorem complete_delta_unique old removed added : NoDup (map key old) ->
  admissible old removed added -> NoDup (map key (added ++ retained removed old)).
Proof.
  intros O [A Allowed]. rewrite map_app. induction A as [|k ks Fresh Tail IH]; simpl.
  - now apply retained_unique.
  - constructor.
    + rewrite in_app_iff. intros [InAdded|InOld]; [contradiction|].
      exact (proj1 (eligible_is_absent old removed k O) (Allowed k (or_introl eq_refl)) InOld).
    + apply IH. intros x I. exact (Allowed x (or_intror I)).
Qed.

(* A cursor or fallback carries its exact owner and root. Refused before
   selection leaves the old index in place. Indeterminate media outcome
   never produces a usable index in this owner. An observed root is a token
   issued only after the actual Pool checkpoint and live install are sealed. *)
Record binding_stamp := Stamp { owner : nat; root : nat }.
Definition agrees x y := Nat.eqb (owner x) (owner y) && Nat.eqb (root x) (root y).
Lemma agrees_exact x y : agrees x y = true <-> x = y.
Proof.
  destruct x, y. unfold agrees; simpl. rewrite andb_true_iff, !Nat.eqb_eq.
  split; [intros [<- <-]; reflexivity|intro H; inversion H; auto].
Qed.
Inductive outcome := Unselected | Uncertain | Installed (observed : binding_stamp).
Definition collect before after old (base : binding_stamp) removed added result :=
  if agrees before base then
    match result with
    | Unselected => Some old
    | Uncertain => None
    | Installed observed =>
        if agrees after observed then Some (added ++ retained removed old) else None
    end
  else None.

Theorem before_selection_unchanged before after old removed added :
  collect before after old before removed added Unselected = Some old.
Proof. unfold collect. rewrite (proj2 (agrees_exact before before) eq_refl). reflexivity. Qed.

Theorem wrong_owner_or_root_cannot_install before after old base removed added seen next :
  collect before after old base removed added (Installed seen) = Some next ->
  before = base /\ after = seen /\ next = added ++ retained removed old.
Proof.
  unfold collect. destruct (agrees before base) eqn:B; try discriminate.
  destruct (agrees after seen) eqn:S; try discriminate. intro E; inversion E.
  now apply agrees_exact in B, S; subst.
Qed.

Theorem uncertain_has_no_usable_key_index before after old base removed added :
  collect before after old base removed added Uncertain = None.
Proof. unfold collect; now destruct (agrees before base). Qed.

(* A successful index lookup agrees with the full cold forward bindings,
   even if the same key was removed and reinserted at a different position. *)
Theorem installed_matches_cold before after old base removed added seen next k p :
  NoDup (map key old) -> admissible old removed added ->
  collect before after old base removed added (Installed seen) = Some next ->
  (lookup k next = Some p <-> In (k,p) (added ++ retained removed old)).
Proof.
  intros O A E. apply wrong_owner_or_root_cannot_install in E as [_ [_ ->]]. split.
  - apply lookup_binding.
  - apply lookup_complete. now apply complete_delta_unique.
Qed.

Print Assumptions complete_delta_unique.
Print Assumptions before_selection_unchanged.
Print Assumptions wrong_owner_or_root_cannot_install.
Print Assumptions uncertain_has_no_usable_key_index.
Print Assumptions installed_matches_cold.

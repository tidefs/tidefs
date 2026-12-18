(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Require Import EcFailureEnvelope DatasetProtection.
Import ListNotations.

(* Fixed roster of exact member incarnations. Compare obligations, not
   just the targets that happen to hold the snapshot when cloned. Each
   required cut needs ONE covering case, not a union of separate cuts. *)
Definition contains_cut (roster : list nat) (need have : loss) :=
  forallb (fun m => negb (need m) || have m) roster.
Definition shareable roster (birth requested : list loss) :=
  forallb (fun need => existsb (contains_cut roster need) birth) requested.
Definition on_roster roster path :=
  forall d, In d path -> forall t, In t (locations d) -> In (member t) roster.

(* The path can be the result of ANY future repair that still meets the
   pinned birth policy. No lineage edge or source catalog entry is used. *)
Theorem shared_after_repair roster birth requested path :
  shareable roster birth requested = true ->
  on_roster roster path -> protected path birth = true ->
  protected path requested = true.
Proof.
  unfold shareable, protected. rewrite !forallb_forall.
  intros S R B need N. specialize (S need N).
  apply existsb_exists in S as [have [H C]]. specialize (B have H).
  unfold complete in *. apply andb_true_iff in B as [Len All].
  apply andb_true_iff. split; [exact Len|].
  apply forallb_forall. intros d D. apply forallb_forall with (x:=d) in All; [|exact D].
  unfold survives in *. apply andb_true_iff in All as [K Good].
  apply andb_true_iff. split; [exact K|].
  eapply larger_loss_covers_subsets_for_shard_count; [|exact Good].
  unfold covers_on. apply forallb_forall. intros t T.
  unfold contains_cut in C. rewrite forallb_forall in C. apply C. now apply (R d D).
Qed.

(* Chaining a clone or restoral across a policy boundary needs no new
   assumption about the old layout as long as BOTH comparisons use this
   same roster. A topology change requires fresh evidence. *)
Theorem share_through_two_edges roster old middle current :
  shareable roster old middle = true -> shareable roster middle current = true ->
  shareable roster old current = true.
Proof.
  unfold shareable. rewrite !forallb_forall. intros A B c C.
  specialize (B c C). apply existsb_exists in B as [m [M MC]].
  specialize (A m M). apply existsb_exists in A as [o [O OM]].
  apply existsb_exists. exists o. split; [exact O|].
  unfold contains_cut in *. rewrite forallb_forall in OM, MC |- *.
  intros x X. specialize (OM x X). specialize (MC x X).
  destruct (c x), (m x), (o x); simpl in *; congruence.
Qed.

(* Members 0 and 1 are in one site, 2 in a second, 3 in a third.
   Two copies initially span sites. A disk-only repair can move the
   second copy next to the first and preserve every single-disk case. *)
Definition disks := map by_members [[]; [0]; [1]; [2]; [3]].
Definition site_cases := by_members [] :: sites.
Definition adjacent := [Dep 1 [Target 0 0; Target 0 1]].
Example accidental_separation_is_not_a_promise :
  protected [shared_root] site_cases = true /\
  protected adjacent disks = true /\ protected adjacent site_cases = false /\
  shareable [0;1;2;3] disks site_cases = false /\
  shareable [0;1;2;3] site_cases disks = true.
Proof. repeat split; reflexivity. Qed.

Print Assumptions shared_after_repair.
Print Assumptions share_through_two_edges.

(* Each level partitions the same complete roster. A policy covers no loss
   and the loss of any ONE class. Repeated masks need no deduplication. *)
Definition class_loss (level : nat -> nat) (x : nat) : loss :=
  fun m => level m =? level x.
Definition one_loss level rows := by_members [] :: map (class_loss level) rows.

Section Partitions.
Variables birth dest : nat -> nat.
Definition refines (rows : list nat) :=
  forall x y, In x rows -> In y rows -> dest x = dest y -> birth x = birth y.

Lemma single_loss_iff rows :
  shareable rows (one_loss birth rows) (one_loss dest rows) = true <-> refines rows.
Proof.
  unfold shareable, one_loss. rewrite forallb_forall. split.
  - intros All x y X Y Same.
    specialize (All (class_loss dest x) (or_intror (in_map _ _ _ X))).
    apply existsb_exists in All as [have [[E|H] C]];
      unfold contains_cut in C; rewrite forallb_forall in C.
    + subst have. specialize (C x X). unfold class_loss in C.
      rewrite Nat.eqb_refl in C. discriminate.
    + apply in_map_iff in H as [z [<- _]].
      pose proof (C x X) as A. specialize (C y Y).
      unfold class_loss in A, C. rewrite <- Same, Nat.eqb_refl in C.
      rewrite Nat.eqb_refl in A. simpl in A, C.
      apply Nat.eqb_eq in A, C. now rewrite A, C.
  - intros R need [<-|InMask]; apply existsb_exists.
    + exists (by_members []). split; [now left|].
      apply forallb_forall. intros m _. reflexivity.
    + apply in_map_iff in InMask as [x [<- X]].
      exists (class_loss birth x). split; [right; now apply in_map|].
      apply forallb_forall. intros y Y. unfold class_loss.
      destruct (dest y =? dest x) eqn:E; [|reflexivity].
      apply Nat.eqb_eq in E. now rewrite (R y x Y X E), Nat.eqb_refl.
Qed.

(* Abstract exact table from destination ID to birth ID. Its lookup and
   update cost depends on the representation, not on this function model. *)
Definition matches (t : nat -> option nat) x :=
  match t (dest x) with None => true | Some b => birth x =? b end.
Definition record_domain (t : nat -> option nat) x d :=
  if d =? dest x then Some (birth x) else t d.
Fixpoint scan_domains rows t :=
  match rows with
  | [] => true
  | x :: xs => matches t x && scan_domains xs (record_domain t x)
  end.

Lemma scan_invariant rows t : scan_domains rows t = true <->
  refines rows /\ forall x, In x rows -> matches t x = true.
Proof.
  revert t. induction rows as [|x xs IH]; intro t.
  - unfold refines. simpl. firstorder.
  - simpl. rewrite andb_true_iff, IH. split.
    + intros [X [R Rest]].
      assert (Agree : forall y, In y xs -> dest y = dest x -> birth y = birth x).
      { intros y Y Same. specialize (Rest y Y). unfold matches, record_domain in Rest.
        rewrite Same, Nat.eqb_refl in Rest. now apply Nat.eqb_eq. }
      split.
      * intros a b [<-|A] [<-|B] E.
        -- reflexivity.
        -- symmetry. apply Agree; auto.
        -- apply Agree; auto.
        -- now apply R.
      * intros y [<-|Y]; [exact X|]. specialize (Rest y Y).
        unfold matches, record_domain in *. destruct (dest y =? dest x) eqn:E; [|exact Rest].
        apply Nat.eqb_eq in E. now rewrite (Agree y Y E), E.
    + intros [R All]. split; [apply All; now left|]. split.
      * intros a b A B E. apply R; simpl; auto.
      * intros y Y. specialize (All y (or_intror Y)). unfold matches, record_domain in *.
        destruct (dest y =? dest x) eqn:E; [|exact All]. apply Nat.eqb_eq in E.
        apply Nat.eqb_eq. apply R; simpl; auto.
Qed.

Theorem one_pass_exact rows :
  scan_domains rows (fun _ => None) =
  shareable rows (one_loss birth rows) (one_loss dest rows).
Proof.
  apply eq_true_iff_eq. rewrite scan_invariant, single_loss_iff.
  split; [tauto|]. intro H. split; [exact H|]. intros. reflexivity.
Qed.
End Partitions.

(* Rack 0 and rack 1 share a site. Checking rack against itself would
   falsely approve a destination that actually needs site protection.
   The error can hide until the last member, even with no ID collision. *)
Example rack_is_not_site :
  let rack := fun m : nat => m in
  let site := fun m : nat => if m =? 1 then 0 else m in
  let empty := fun _ : nat => @None nat in
  scan_domains rack rack [0;2;3;1] empty = true /\
  scan_domains rack site [0;2;3;1] empty = false /\
  scan_domains site rack [0;2;3;1] empty = true.
Proof. repeat split; reflexivity. Qed.

Print Assumptions one_pass_exact.

(* Growing a roster does not move the old fragments. If existing members
   keep their domains, a loss in the larger roster, restricted to old
   targets, is either an old class loss or no loss. This says nothing
   about a replacement that writes to one of the new members. *)
Theorem unchanged_after_add level old added path :
  on_roster old path -> protected path (one_loss level old) = true ->
  protected path (one_loss level (old ++ added)) = true.
Proof.
  intros R P. eapply shared_after_repair; [|exact R|exact P].
  unfold shareable, one_loss. apply forallb_forall.
  intros need [<-|H]; apply existsb_exists.
  - exists (by_members []). split; [now left|].
    apply forallb_forall. intros m _. reflexivity.
  - apply in_map_iff in H as [x [<- _]].
    destruct (in_dec Nat.eq_dec (level x) (map level old)) as [Here|Absent].
    + apply in_map_iff in Here as [y [Same Y]].
      exists (class_loss level y). split; [right; now apply in_map|].
      apply forallb_forall. intros m _. unfold class_loss. rewrite Same.
      now destruct (level m =? level x).
    + exists (by_members []). split; [now left|].
      apply forallb_forall. intros m M. unfold class_loss.
      destruct (level m =? level x) eqn:E; [|reflexivity].
      exfalso. apply Absent. apply in_map_iff. exists m. split; [now apply Nat.eqb_eq|exact M].
Qed.

(* A move needs the entire projected roster. Rebuild both lists from the
   selected policies: retained includes every live or pinned obligation
   on this dependency, even those subsumed at the time of the clone. *)
Definition extra_cases roster birth (retained_cases : list loss) :=
  filter (fun c => negb (existsb (contains_cut roster c) birth)) retained_cases.

Theorem exact_repair_check roster birth retained_cases path :
  on_roster roster path ->
  protected path (birth ++ extra_cases roster birth retained_cases) =
  protected path (birth ++ retained_cases).
Proof.
  intro R. unfold protected, extra_cases. rewrite !forallb_app.
  destruct (forallb (complete path) birth) eqn:B; simpl; [|reflexivity].
  apply eq_true_iff_eq. rewrite !forallb_forall. split.
  - intros Check c C. destruct (existsb (contains_cut roster c) birth) eqn:E.
    + assert (S : shareable roster birth [c] = true).
      { unfold shareable. simpl. now rewrite E. }
      pose proof (shared_after_repair roster birth [c] path S R B) as Good.
      unfold protected in Good. simpl in Good. now rewrite andb_true_r in Good.
    + apply Check. apply filter_In. split; [exact C|]. now rewrite E.
  - intros Check c C. apply filter_In in C. now apply Check, C.
Qed.

Example adding_a_disk_changes_the_next_repair :
  let old := [0;2;3] in
  let roster := old ++ [1] in
  let disk := fun m : nat => m in
  let site := fun m : nat => if m =? 1 then 0 else m in
  shareable old (one_loss disk old) (one_loss site old) = true /\
  shareable roster (one_loss disk roster) (one_loss site roster) = false /\
  protected [shared_root] (disks ++ site_cases) = true /\
  extra_cases roster disks site_cases = [by_members [0;1]] /\
  protected adjacent disks = true /\
  protected adjacent (disks ++ extra_cases roster disks site_cases) = false.
Proof. repeat split; reflexivity. Qed.

Print Assumptions unchanged_after_add.
Print Assumptions exact_repair_check.

Module Supports.
(* One protection class on the union of two immutable graphs. A vertex
   identifies an exact birth. Each parent slot occurs once, even when two
   slots refer to the same child. Direct inputs include the retained pins. *)
Section Graph.
Variable parents : nat -> list nat.
Variable rank : nat -> nat.
Hypothesis ordered : forall x p, In p (parents x) -> rank p < rank x.

Inductive reaches (direct : nat -> nat) : nat -> Prop :=
| anchor x : 0 < direct x -> reaches direct x
| descend p x : reaches direct p -> In p (parents x) -> reaches direct x.

Definition active (count : nat -> nat) p := 0 <? count p.
Definition exact (direct count : nat -> nat) := forall x,
  count x = direct x + length (filter (active count) (parents x)).

Theorem present_iff direct count (H : exact direct count) x :
  0 < count x <-> reaches direct x.
Proof.
  assert (step : forall y, 0 < count y <->
    0 < direct y \/ exists p, In p (parents y) /\ 0 < count p).
  { intro y. rewrite (H y). split.
    - intro B. destruct (Nat.eq_dec (direct y) 0) as [Z|N]; [right|left; lia].
      destruct (filter (active count) (parents y)) as [|p ps] eqn:E;
        [simpl in B; lia|].
      exists p. assert (P : In p (filter (active count) (parents y))) by
        (rewrite E; simpl; auto).
      apply filter_In in P as [I A].
      split; [exact I|now apply Nat.ltb_lt].
    - intros [B|[p [I B]]]; [lia|].
      assert (A : In p (filter (active count) (parents y))) by
        (apply filter_In; split; [exact I|now apply Nat.ltb_lt]).
      destruct (filter (active count) (parents y)); simpl in *; [contradiction|lia]. }
  split.
  - remember (rank x) as n eqn:E. revert x E.
    induction n as [n IH] using lt_wf_ind. intros x E B. apply step in B as [D|[p [I P]]].
    + now apply anchor.
    + apply (descend direct p x); [|exact I]. apply (IH (rank p));
        [subst; now apply ordered|reflexivity|exact P].
  - intro R. induction R; apply step; [now left|right; eauto].
Qed.

(* New active parents send one addition per outgoing slot. An active
   parent whose count merely changed sends nothing. Reverse for drops. *)
Definition added before after ps := length (filter
  (fun p => negb (active before p) && active after p) ps).

Lemma balance before after ps :
  length (filter (active before) ps) + added before after ps =
  length (filter (active after) ps) + added after before ps /\
  added after before ps <= length (filter (active before) ps).
Proof.
  unfold added. induction ps as [|p ps IH]; [simpl; lia|].
  cbn [filter]. destruct (active before p), (active after p); simpl; lia.
Qed.

Theorem update_iff roots next before after (H : exact roots before) :
  exact next after <-> forall x,
    let drops := roots x + added after before (parents x) in
    drops <= before x /\
    after x = before x - drops + next x + added before after (parents x).
Proof.
  split; intros A x; specialize (A x); specialize (H x);
    pose proof (balance before after (parents x)); simpl in *; lia.
Qed.
End Graph.

Print Assumptions present_iff.
Print Assumptions update_iff.
End Supports.

Module ExportedCloneCreate.
(* Authenticated identities stand for full source-root references and
   parent incarnations. The ordinary selector publishes one typed root
   and its lineage together, admitting the protected credit separately. *)
Definition exact_admission (snapshot parent current_snapshot current_parent : nat) complete :=
  (snapshot =? current_snapshot) && (parent =? current_parent) && complete.

Definition select_clone generation snapshot parent current_snapshot current_parent
    (complete funded selected : bool) (old : option (nat * nat)) :=
  if exact_admission snapshot parent current_snapshot current_parent complete && funded && selected
  then Some (S generation, current_snapshot) else old.

Theorem untrusted_source_cannot_authorize_retirement snapshot parent s p complete :
  snapshot <> s \/ parent <> p \/ complete = false ->
  exact_admission snapshot parent s p complete = false.
Proof.
  unfold exact_admission. intros [S | [P | ->]].
  - now rewrite (proj2 (Nat.eqb_neq _ _) S).
  - now rewrite (proj2 (Nat.eqb_neq _ _) P), andb_false_r.
  - now rewrite andb_false_r.
Qed.

Theorem before_selection_keeps_prior_clone_catalog generation snapshot parent s p complete funded old :
  select_clone generation snapshot parent s p complete funded false old = old.
Proof. unfold select_clone. now rewrite andb_false_r. Qed.

Theorem after_selection_exposes_exact_source_at_current_birth generation snapshot parent old :
  select_clone generation snapshot parent snapshot parent true true true old =
  Some (S generation, snapshot).
Proof. unfold select_clone, exact_admission. now rewrite !Nat.eqb_refl. Qed.

Print Assumptions untrusted_source_cannot_authorize_retirement.
Print Assumptions before_selection_keeps_prior_clone_catalog.
Print Assumptions after_selection_exposes_exact_source_at_current_birth.
End ExportedCloneCreate.

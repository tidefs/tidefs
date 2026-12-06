(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List.
Require Import Rename RenameEffects.

(* The directory enumeration may contain repeated inode IDs (hard links).
   Its order is immaterial. Selection takes place on the AFTER directory. *)
Inductive choice := Retain | Evict.
Definition choose (still_linked : bool) := if still_linked then Retain else Evict.
Section Admission.
Context {Name Inode Data Handle : Type}.
Variable eq_id : forall x y : Inode, {x=y}+{x<>y}.
Definition linked (d : Name -> option Inode) i := exists k, d k = Some i.
Definition scan i (values : list Inode) := existsb (fun v => if eq_id v i then true else false) values.
Lemma scan_exact i values : scan i values = true <-> In i values.
Proof.
  unfold scan. rewrite existsb_exists. split.
  - intros [v [Hin E]]. destruct (eq_id v i); [subst; exact Hin|discriminate].
  - intro H. exists i. split; [exact H|]. destruct (eq_id i i); congruence.
Qed.
Definition eviction (candidate : option Inode) values := match candidate with
  | None => None | Some i => match choose (scan i values) with Retain => None | Evict => Some i end end.
Theorem eviction_exact d values c i : (forall v, In v values <-> linked d v) ->
  eviction c values = Some i <-> c = Some i /\ ~ linked d i.
Proof.
  intro H. destruct c as [v|]; cbn [eviction].
  - destruct (scan v values) eqn:S; cbn [choose].
    + split; [discriminate|]. intros [E Hnot]. injection E as E; subst.
      exfalso; apply Hnot. apply H, scan_exact; exact S.
    + split.
      * intro E. split; [exact E|]. injection E as E; subst. intro L.
        apply H, scan_exact in L. congruence.
      * intros [E _]; exact E.
  - split; [discriminate|intros [Hbad _]; discriminate].
Qed.

(* The preconditions on the namespace transition: no new identities, and
   only the reported candidate can lose its final name. *)
Definition covered (before after : Name -> option Inode) candidate := forall i,
  (linked after i -> linked before i) /\ (linked before i -> candidate <> Some i -> linked after i).
Definition cut (victim : option Inode) (table : Inode -> option Data) i :=
  match victim with None => table i | Some v => if eq_id i v then None else table i end.
Theorem table_refinement before after c values table :
  covered before after c -> (forall v, In v values <-> linked after v) ->
  (forall v, (exists p, table v = Some p) <-> linked before v) -> forall i p,
  cut (eviction c values) table i = Some p <-> table i = Some p /\ linked after i.
Proof.
  intros Hcov Henum Htable i p. destruct (Hcov i) as [_ Hkeep].
  destruct (eviction c values) as [v|] eqn:E; cbn [cut].
  - apply (proj1 (eviction_exact _ _ _ _ Henum)) in E as [Ec Gone].
    destruct (eq_id i v) as [->|Ne].
    + split; [discriminate|intros [_ L]; contradiction].
    + split; [|tauto]. intro T. split; [exact T|]. apply Hkeep; [apply Htable; eauto|congruence].
  - split; [|tauto]. intro T. split; [exact T|].
    destruct c as [v|].
    + destruct (eq_id i v) as [->|Ne].
      * destruct (scan v values) eqn:S; [apply Henum, scan_exact; exact S|].
        cbn [eviction] in E. rewrite S in E; discriminate.
      * apply Hkeep; [apply Htable; eauto|congruence].
    + apply Hkeep; [apply Htable; eauto|discriminate].
Qed.

Corollary table_domain before after c values table :
  covered before after c -> (forall v, In v values <-> linked after v) ->
  (forall v, (exists p, table v = Some p) <-> linked before v) -> forall i,
  (exists p, cut (eviction c values) table i = Some p) <-> linked after i.
Proof.
  intros H E T i. split.
  - intros [p P]. apply (proj1 (table_refinement _ _ _ _ _ H E T i p)) in P; tauto.
  - intro L. destruct (proj2 (T i) (proj1 (H i) L)) as [p P].
    exists p; apply (proj2 (table_refinement _ _ _ _ _ H E T i p)); auto.
Qed.

(* A live pin stores its own placement; reading it does not consult the name
   or inode table. Namespace pruning takes no operation on the pin table. *)
Record view := View { durable : Inode -> option Data; pins : Handle -> option Data }.
Definition prune victim v := View (cut victim (durable v)) (pins v).
Theorem detached_open d values i v h p :
  (forall j, In j values <-> linked d j) -> ~ linked d i -> pins v h = Some p ->
  let next := prune (eviction (Some i) values) v in
  durable next i = None /\ pins next h = Some p.
Proof.
  intros Enum Gone Pin. rewrite (proj2 (eviction_exact _ _ _ _ Enum) (conj eq_refl Gone)).
  cbn [prune durable pins cut]. destruct (eq_id i i); [auto|contradiction].
Qed.
End Admission.

Section Operations.
Context {Name Inode : Type}.
Variable eq_name : forall x y : Name, {x=y}+{x<>y}.
Variable eq_inode : forall x y : Inode, {x=y}+{x<>y}.
Theorem unlink_covered (d : Name -> option Inode) k old : d k = Some old ->
  covered d (put eq_name d k None) (Some old).
Proof.
  intros H i. split.
  - intros [q L]. unfold put in L. destruct (eq_name q k); [discriminate|exists q; exact L].
  - intros [q L] Ne. exists q. rewrite put_elsewhere; congruence.
Qed.

Theorem rename_covered (d : Name -> option Inode) src dst s m a c :
  d src = Some s -> allowed m s (d dst) a -> expected a (d dst) = Publish c ->
  covered d (stage eq_name a d src dst) c.
Proof.
  intros Hs Ha R i. destruct a; try discriminate; injection R as C; subst c.
  - pose proof (move_observations eq_name eq_inode m d src dst s Hs
      (proj1 (plan_exact eq_inode _ _ _ _) Ha)) as [S [D Other]]. split.
    + intros [q L]. destruct (eq_name q src) as [->|Ns]; [congruence|].
      destruct (eq_name q dst) as [->|Nd].
      * exists src; congruence.
      * exists q; rewrite <- Other; assumption.
    + intros [q L] Ne. destruct (eq_name q src) as [->|Ns]; [exists dst; congruence|].
      destruct (eq_name q dst) as [->|Nd]; [congruence|]. exists q; rewrite Other; assumption.
  - destruct (d dst) as [t|] eqn:Ht; [|inversion Ha].
    pose proof (exchange_observations eq_name eq_inode d src dst s t Hs Ht) as Obs.
    assert (P : plan Exchange (classify eq_inode s (d dst)) = Swap).
    { rewrite Ht. inversion Ha; subst. apply (proj1 (plan_exact eq_inode _ _ _ _) Ha). }
    rewrite P in Obs. destruct Obs as [S [D Other]]. split.
    + intros [q L]. destruct (eq_name q src) as [->|Ns]; [exists dst; congruence|].
      destruct (eq_name q dst) as [->|Nd]; [exists src; congruence|].
      exists q; rewrite <- Other; assumption.
    + intros [q L] _. destruct (eq_name q src) as [->|Ns]; [exists dst; congruence|].
      destruct (eq_name q dst) as [->|Nd]; [exists src; congruence|].
      exists q; rewrite Other; assumption.
Qed.
End Operations.

(* Hard link creation adds a name only for an already linked inode. *)
Theorem link_covered {N I : Type} (eqn : forall x y : N, {x=y}+{x<>y})
    (d : N -> option I) k i : d k = None -> linked d i ->
    covered d (put eqn d k (Some i)) None.
Proof.
  intros Vac Live j. split.
  - intros [q L]; unfold put in L. destruct (eqn q k); [injection L as E; subst; exact Live|exists q; exact L].
  - intros [q L] _. exists q. rewrite put_elsewhere; congruence.
Qed.

(* Lower to two primitive operations on the cloned inode table. A dirty result
   tells the caller to reserve and submit a replacement inode-table frame. *)
Section TableTarget.
Context {Inode Table Data : Type}.
Variable eq_id : forall x y : Inode, {x=y}+{x<>y}.
Variable get : Table -> Inode -> option Data.
Variable remove : Table -> Inode -> Table.
Hypothesis remove_law : forall t i q, get (remove t i) q = cut eq_id (Some i) (get t) q.
Definition execute c (i : Inode) t := match c with Retain => (t,false) | Evict => (remove t i,true) end.
Definition run_prune (candidate : option Inode) values t := match candidate with
  | None => (t,false) | Some i => execute (choose (scan eq_id i values)) i t end.
Theorem run_prune_refines candidate values t :
  let result := run_prune candidate values t in
  let victim := eviction eq_id candidate values in
  (snd result = true <-> exists i, victim = Some i) /\
  forall q, get (fst result) q = cut eq_id victim (get t) q.
Proof.
  destruct candidate as [i|]; cbn [run_prune eviction];
    try destruct (choose (scan eq_id i values)); cbn [execute fst snd cut]; split.
  all: try solve [split; [discriminate|intros [? E]; discriminate]].
  all: try solve [split; eauto].
  all: try reflexivity. apply remove_law.
Qed.
End TableTarget.

(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List Bool.Bool.
Import ListNotations.

(* Plain READDIR snapshots contain names and inode numbers, not data access
   capabilities. A file handle or a lookup reference can address an inode. *)
Inductive guard := First | Second | Either (l r : guard).
Fixpoint test g (a b : bool) := match g with First => a | Second => b
  | Either l r => if test l a b then true else test r a b end.
Definition external_guard := Either First Second. (* lookup or file handle *)
Definition retention_guard := Either First Second. (* named or external *)
Definition protect linked lookup opened :=
  test retention_guard linked (test external_guard lookup opened).
Theorem protect_exact linked lookup opened : protect linked lookup opened = true <->
  linked = true \/ lookup = true \/ opened = true.
Proof. destruct linked, lookup, opened; simpl; intuition discriminate. Qed.

Section Sweep.
Context {Inode Serial Placement Store : Type}.
Variable eq_serial : forall x y : Serial, {x=y}+{x<>y}.
Variable get : Store -> Serial -> option Placement.
Variable erase : Store -> Serial -> Store.
Hypothesis erase_law : forall t h q, get (erase t h) q = if eq_serial q h then None else get t q.
Variables linked lookup opened : Inode -> bool.
Definition needed i := protect (linked i) (lookup i) (opened i).
Definition row := (Inode * Serial)%type.

(* BTreeMap::retain visits each binding once. Drop also removes its serial
   from the placement map. No ordering of the visit is assumed. *)
Fixpoint sweep (rows : list row) (t : Store) : list row * Store :=
  match rows with
  | [] => ([],t)
  | (i,h)::rest => if needed i then
      let '(kept,final) := sweep rest t in ((i,h)::kept,final)
    else sweep rest (erase t h)
  end.
Theorem retained_exact rows t i h : In (i,h) (fst (sweep rows t)) <->
  In (i,h) rows /\ needed i = true.
Proof.
  revert t; induction rows as [|[j k] rest IH]; intro t; [cbn; tauto|].
  cbn [sweep]. destruct (needed j) eqn:K.
  - specialize (IH t). destruct (sweep rest t) as [kept final]; cbn in *.
    split.
    + intros [E|H]; [inversion E; subst; auto|tauto].
    + intros [[E|H] N]; [left; exact E|right; tauto].
  - rewrite IH; cbn [In]. split; [tauto|]. intros [[E|H] N]; [inversion E; subst; congruence|auto].
Qed.

(* Exact final observation at ANY serial, including placements belonging to
   other users of the store, not merely serials in this traversal. *)
Fixpoint dropped (rows : list row) q := match rows with [] => false
  | (i,h)::rest => if needed i then dropped rest q else
    if eq_serial q h then true else dropped rest q end.
Theorem placement_exact rows t q : get (snd (sweep rows t)) q =
  if dropped rows q then None else get t q.
Proof.
  revert t; induction rows as [|[i h] rest IH]; intro t; [reflexivity|].
  cbn [sweep dropped]; destruct (needed i).
  - specialize (IH t). destruct (sweep rest t); exact IH.
  - rewrite IH,erase_law. destruct (eq_serial q h), (dropped rest q); reflexivity.
Qed.
Lemma dropped_witness rows q : dropped rows q = true <->
  exists i, In (i,q) rows /\ needed i = false.
Proof.
  induction rows as [|[i h] rest IH]; cbn [dropped In]; [split; [discriminate|intros [? [F _]]; contradiction]|].
  destruct (needed i) eqn:N.
  - rewrite IH. split; [intros [j [R K]]; exists j; auto|].
    intros [j [[E|R] K]]; [inversion E; subst; congruence|eauto].
  - destruct (eq_serial q h) as [->|Ne].
    + split; [intros _; exists i; auto|reflexivity].
    + rewrite IH. split; [intros [j [R K]]; exists j; auto|].
      intros [j [[E|R] K]]; [inversion E; congruence|eauto].
Qed.
Definition owned (rows : list row) := forall i j h,
  In (i,h) rows -> In (j,h) rows -> i = j.
Theorem live_pin_preserved rows t i h : owned rows -> In (i,h) rows ->
  (linked i = true \/ lookup i = true \/ opened i = true) ->
  In (i,h) (fst (sweep rows t)) /\ get (snd (sweep rows t)) h = get t h.
Proof.
  intros Own Inp Live. apply protect_exact in Live. split.
  - apply retained_exact; auto.
  - rewrite placement_exact. destruct (dropped rows h) eqn:D; [|reflexivity].
    apply dropped_witness in D as [j [J N]]. specialize (Own i j h Inp J); subst j.
    unfold needed in N; congruence.
Qed.
Theorem idle_detached_released rows t i h : In (i,h) rows ->
  linked i = false -> lookup i = false -> opened i = false ->
  ~ In (i,h) (fst (sweep rows t)) /\ get (snd (sweep rows t)) h = None.
Proof.
  intros R L K O. assert (N : needed i = false) by (unfold needed; rewrite L,K,O; reflexivity).
  split.
  - intro H; apply retained_exact in H; intuition congruence.
  - rewrite placement_exact. assert (D : dropped rows h = true) by (apply dropped_witness; eauto).
    rewrite D; reflexivity.
Qed.
End Sweep.

Section Carrier.
Context {Inode : Type}.
Variable eq_id : forall x y : Inode, {x=y}+{x<>y}.
Inductive entry := File (id : Inode) | DirectorySnapshot (rows : list Inode).
Definition addresses i e := match e with File j => if eq_id i j then true else false
  | DirectorySnapshot _ => false end.
Definition file_ref i := existsb (addresses i).
Theorem file_ref_exact i entries : file_ref i entries = true <-> In (File i) entries.
Proof.
  unfold file_ref; rewrite existsb_exists. split.
  - intros [[j|rs] [H E]]; cbn in E; [destruct (eq_id i j); [congruence|discriminate]|discriminate].
  - intros H. exists (File i). split; [exact H|cbn; destruct (eq_id i i); congruence].
Qed.
End Carrier.

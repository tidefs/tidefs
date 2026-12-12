(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith List Lia.
Import ListNotations.

(* One downstream mutation domain. Cells denote canonical physical conflicts,
   including aliases and control records. Each effect is one possible touch;
   a multi-cell command contributes all its touches until terminal. *)
Record effect := Touch { serial : nat; cell : nat }.
Record sink := Sink { closed_through : nat; outstanding : list effect }.

Section Handoff.
(* Upper bound on every grant already issued through the outgoing serial,
   whether the old sender is reachable or not. Newer grants are outside the
   old-epoch safety question. A retired grant cannot acquire a new scope. *)
Variable permitted : effect -> Prop.
Variable outgoing : nat.
Variable protected : nat -> Prop.
Definition conflict e := serial e <= outgoing /\ protected (cell e).
Definition can_enter s e := closed_through s < serial e /\ permitted e.
Definition clear s := forall e, conflict e -> ~ In e (outstanding s).
Definition shut s := forall e, conflict e -> ~ can_enter s e.

(* Raising the durable floor cannot recall hardware commands. A terminal
   removes one matching effect only after its last possible media change.
   Crashes with unknown floors or missing inventories cannot use this model. *)
Inductive step : sink -> sink -> Prop :=
  | issue s e : can_enter s e ->
      step s (Sink (closed_through s) (e :: outstanding s))
  | close s floor : closed_through s <= floor ->
      step s (Sink floor (outstanding s))
  | terminal floor before e after :
      step (Sink floor (before ++ e :: after)) (Sink floor (before ++ after)).
Inductive reaches : sink -> sink -> Prop :=
  | here s : reaches s s
  | later s t u : step s t -> reaches t u -> reaches s u.

Lemma stable s t : step s t -> shut s /\ clear s -> shut t /\ clear t.
Proof.
  intros H [S C]. destruct H as [s e E|s f F|f l e r].
  - split; [exact S|]. intros x X [<-|I].
    + exact (S e X E).
    + exact (C x X I).
  - split; [|exact C]. intros x X [L P]. apply (S x X).
    cbn in L. split; [lia|exact P].
  - split; [exact S|]. intros x X I. apply (C x X).
    cbn in *. rewrite in_app_iff in *. simpl. tauto.
Qed.

(* In this conservative machine, exclusion now is necessary and sufficient
   for no possible future old effect on protected cells. *)
Theorem exact_cut s :
  shut s /\ clear s <-> forall t, reaches s t -> clear t.
Proof.
  split.
  - intros G t R. induction R as [|s u t H _ IH].
    + exact (proj2 G).
    + exact (IH (stable _ _ H G)).
  - intro All. split; [|exact (All s (here s))].
    intros e C E. apply (All _ (later _ _ _ (issue _ _ E) (here _)) e C).
    now left.
Qed.

Theorem drained_floor s : outgoing <= closed_through s -> clear s ->
  forall t, reaches s t -> clear t.
Proof.
  intros F C. apply exact_cut. split; [|exact C]. intros e [L _] [G _]. lia.
Qed.
End Handoff.

(* The successor will use payload cell 1 and selector 9. The old payload
   occupies cell 0. A shared selector defeats payload-only partitioning. *)
Definition next_cells x := x = 1 \/ x = 9.
Definition old_scope e := cell e = 0 \/ cell e = 9.
Example empty_queue_is_not_closure : ~ shut old_scope 3 next_cells (Sink 2 []).
Proof.
  intro H. apply (H (Touch 3 9)); unfold conflict, next_cells, can_enter, old_scope; simpl; auto.
Qed.
Example closed_but_exposed : ~ clear 3 next_cells (Sink 3 [Touch 3 9]).
Proof.
  intro H. apply (H (Touch 3 9)); unfold conflict, next_cells; simpl; auto.
Qed.
Example disjoint_old_work_can_remain :
  forall t, reaches old_scope (Sink 3 [Touch 3 0]) t -> clear 3 next_cells t.
Proof.
  apply drained_floor; [reflexivity|].
  intros e [_ P] [E|[]]. subst. unfold next_cells in P. simpl in P. lia.
Qed.

Print Assumptions exact_cut.
Print Assumptions drained_floor.

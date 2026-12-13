(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Lia List.
Import ListNotations.

(* A run is named by its selected mapping page. The caller checks its logical
   bounds and frame bounds. Offsets below are measured in verification units,
   not bytes. This models aligned replacement, not partial-sector I/O. *)
Section Mapping.
  Context {Frame Grant Value : Type}.
  Inductive backing := Hole | Unwritten (owner : Grant) | Stored (frame : Frame) (first : nat).
  Definition skip (r : backing) (n : nat) :=
    match r with Stored f k => Stored f (k + n) | other => other end.
  Variable verify : Frame -> nat -> option Value.
  Inductive observation := Zero | Bytes (v : Value) | Unreadable.
  Definition read (r : backing) (i : nat) :=
    match r with
    | Stored f k => match verify f (k+i) with Some v => Bytes v | None => Unreadable end
    | _ => Zero
    end.

  (* Split one predecessor at [lo, hi). Offset zero in the suffix must
     still designate unit hi of the same predecessor, not unit zero. *)
  Definition at_unit (old replacement : backing) (lo hi i : nat) :=
    if i <? lo then (old, i) else if i <? hi then (replacement, i-lo)
    else (skip old hi, i-hi).
  Definition observe (slot : backing * nat) := read (fst slot) (snd slot).

  Theorem surviving_slices_read_exactly old replacement lo hi i :
    lo <= hi -> (i < lo \/ hi <= i) ->
    observe (at_unit old replacement lo hi i) = read old i.
  Proof.
    intros Ordered Outside. unfold at_unit. destruct (i <? lo) eqn:L; [reflexivity|].
    apply Nat.ltb_ge in L. assert (H : hi <= i) by lia. apply Nat.ltb_ge in H.
    rewrite H. destruct old; cbn [skip observe fst snd read]; try reflexivity.
    now replace (first + hi + (i-hi)) with (first+i) by lia.
  Qed.
  Theorem inside_reads_only_replacement old replacement lo hi i :
    lo <= i < hi -> observe (at_unit old replacement lo hi i) = read replacement (i-lo).
  Proof. intros [L H]. apply Nat.ltb_ge in L. apply Nat.ltb_lt in H.
    unfold at_unit. now rewrite L, H. Qed.
  Corollary damaged_replacement_is_not_a_hole old f k lo hi i :
    lo <= i < hi -> verify f (k+(i-lo)) = None ->
    observe (at_unit old (Stored f k) lo hi i) = Unreadable.
  Proof. intros InRange Bad. rewrite inside_reads_only_replacement by exact InRange.
    cbn [read]. now rewrite Bad. Qed.
  Theorem split_preserves_unspent_grant owner replacement lo hi i :
    hi <= i -> lo <= hi -> fst (at_unit (Unwritten owner) replacement lo hi i) = Unwritten owner.
  Proof. intros H L. unfold at_unit. assert (G : lo <= i) by lia.
    apply Nat.ltb_ge in H, G. now rewrite H, G. Qed.
End Mapping.

(* One checked span in file order. Each nonempty slice retains its own
   source offset. Frame identifies the exact immutable dependency, after
   refusing conflicting bindings for one key. No physical reuse is implied. *)
Module Span.
Section Dependencies.
Context {Frame Grant : Type}.
Variable eqf : forall x y : Frame, {x = y} + {x <> y}.

Definition sources (xs : list (@backing Frame Grant)) :=
  flat_map (fun x => match x with Stored f _ => [f] | _ => [] end) xs.

Definition add (seen : list Frame) f :=
  if in_dec eqf f seen then seen else seen ++ [f].
Definition deps xs := fold_left add (sources xs) [].

Lemma scan fs seen : NoDup seen ->
  let out := fold_left add fs seen in
  NoDup out /\ (exists tail, out = seen ++ tail) /\
  (forall f, In f out <-> In f seen \/ In f fs).
Proof.
  revert seen. induction fs as [|x fs IH]; intros seen U; cbn [fold_left].
  - split; [assumption|]. split; [exists []; now rewrite app_nil_r|].
    intro f. simpl. tauto.
  - remember (add seen x) as next eqn:E. unfold add in E.
    destruct (in_dec eqf x seen) as [Yes|No]; subst next.
    + destruct (IH seen U) as [D [P M]]. split; [exact D|]. split; [exact P|].
      intro f. rewrite M. simpl. split; [tauto|]. intros [H|[<-|H]]; auto.
    + assert (N : NoDup (seen ++ [x])).
      { apply NoDup_app; [exact U|repeat constructor; simpl; tauto|].
        intros y I [H|[]]. now subst. }
      destruct (IH _ N) as [D [[t T] M]]. split; [exact D|]. split.
      * exists (x :: t). rewrite T, <- app_assoc. reflexivity.
      * intro f. rewrite M, in_app_iff. simpl. tauto.
Qed.

Theorem exact xs : NoDup (deps xs) /\
  (forall f, In f (deps xs) <-> In f (sources xs)).
Proof.
  destruct (scan (sources xs) [] (NoDup_nil _)) as [D [_ M]].
  split; [exact D|]. intro f. unfold deps. rewrite M. simpl. tauto.
Qed.

Theorem first_use left f offset right : ~ In f (sources left) ->
  exists tail, deps (left ++ Stored f offset :: right) = deps left ++ f :: tail.
Proof.
  intro Fresh. destruct (exact left) as [U M].
  assert (E : add (deps left) f = deps left ++ [f]).
  { unfold add. destruct (in_dec eqf f (deps left)) as [I|]; [now apply M in I|reflexivity]. }
  unfold deps, sources. rewrite flat_map_app, fold_left_app. cbn [flat_map app fold_left].
  fold (sources left) (sources right). fold (deps left). rewrite E.
  assert (N : NoDup (deps left ++ [f])).
  { apply NoDup_app; [exact U|repeat constructor; simpl; tauto|].
    intros y I [H|[]]. subst. now apply M in I. }
  destruct (scan (sources right) _ N) as [_ [[t T] _]].
  exists t. rewrite T, <- app_assoc. reflexivity.
Qed.

(* Drop one outgoing dependency of this span, not one per overwritten
   slice. Other spans, readers and snapshots retain independent pins. *)
Definition dropped old new :=
  filter (fun f => if in_dec eqf f (deps new) then false else true) (deps old).

Theorem last_use left cut replacement right f :
  In f (dropped (left ++ cut ++ right) (left ++ replacement ++ right)) <->
  In f (sources cut) /\ ~ In f (sources left) /\
  ~ In f (sources replacement) /\ ~ In f (sources right).
Proof.
  unfold dropped. rewrite filter_In.
  assert (absent : forall xs, (if in_dec eqf f xs then false else true) = true
                              <-> ~ In f xs).
  { intro xs. destruct (in_dec eqf f xs); split; congruence. }
  rewrite absent, !(proj2 (exact _) f). unfold sources.
  rewrite !flat_map_app, !in_app_iff. tauto.
Qed.
End Dependencies.
End Span.

Print Assumptions Span.exact.
Print Assumptions Span.first_use.
Print Assumptions Span.last_use.

(* With one grant, in one member's usable space, separate permanent growth
   from the peak space for safely selecting and retiring a predecessor. The
   latter may be reused only after verified retirement, never on a promise. *)
Definition funded (available remaining per_unit workspace : nat) :=
  remaining * per_unit + workspace <= available.
Theorem conversion_preserves_funding available remaining per_unit workspace permanent :
  funded available (S remaining) per_unit workspace -> permanent <= per_unit ->
  funded (available-permanent) remaining per_unit workspace.
Proof. unfold funded. cbn. lia. Qed.
Theorem no_room_for_staging remaining per_unit workspace :
  0 < workspace -> ~ funded (remaining * per_unit) remaining per_unit workspace.
Proof. unfold funded. lia. Qed.

(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
(* One regular inode, a live writer, distinct admitted parents. The double
   edit is private until one complete authenticated selector is stable. *)
Section CrossParent.
  Context {Parent Name Inode : Type}.
  Variable parent_eq : forall p q : Parent, {p = q} + {p <> q}.
  Variable name_eq : forall n m : Name, {n = m} + {n <> m}.
  Definition namespace := Parent -> Name -> option Inode.
  Definition put (old : namespace) p n v : namespace :=
    fun q m => if parent_eq q p then if name_eq m n then v else old q m
               else old q m.
  Lemma at_put old p n v : put old p n v p n = v.
  Proof. unfold put; destruct (parent_eq p p), (name_eq n n); congruence. Qed.
  Lemma outside_put old p n v q m :
    q <> p \/ m <> n -> put old p n v q m = old q m.
  Proof. intros []; unfold put; destruct (parent_eq q p), (name_eq m n); congruence. Qed.

  Definition staged (old : namespace) p n q m : namespace :=
    put (put old p n None) q m (old p n).
  Inductive phase := Unpublished | Prepared | Selected.
  Definition visible (where_ : phase) (old next : namespace) : namespace :=
    match where_ with Selected => next | _ => old end.

  Theorem selected_exact old p n q m inode :
    p <> q -> old p n = Some inode -> old q m = None ->
    let next := visible Selected old (staged old p n q m) in
    next p n = None /\ next q m = Some inode /\
    forall r a, (r <> p \/ a <> n) -> (r <> q \/ a <> m) -> next r a = old r a.
  Proof.
    intros Diff Source Vacant.
    change (put (put old p n None) q m (old p n) p n = None /\
            put (put old p n None) q m (old p n) q m = Some inode /\
            forall r a, (r <> p \/ a <> n) -> (r <> q \/ a <> m) ->
              put (put old p n None) q m (old p n) r a = old r a).
    split.
    - rewrite outside_put by now left. apply at_put.
    - split.
      + rewrite at_put. assumption.
      + intros r a P Q; rewrite (outside_put _ q m (old p n) r a Q).
        now apply outside_put.
  Qed.

  Theorem prepared_keeps_both_old old p n q m :
    visible Prepared old (staged old p n q m) = old.
  Proof. reflexivity. Qed.

  Variable equal_graph : namespace -> namespace -> bool.
  Hypothesis equal_graph_sound : forall x y, equal_graph x y = true -> x = y.
  (* In the implementation this denotes an exact authenticated plan, including
     the parents' inode data and placement, not a match on just two names. *)
  Definition repair old p n q m candidate :=
    if equal_graph candidate (staged old p n q m) then Some candidate else None.
  Theorem repair_selects_only_exact old p n q m candidate next :
    repair old p n q m candidate = Some next -> next = staged old p n q m.
  Proof.
    unfold repair. destruct (equal_graph candidate (staged old p n q m)) eqn:Checked;
      try discriminate. intros H. inversion H; subst. now apply equal_graph_sound.
  Qed.

  Theorem repair_rejects_split old p n q m inode :
    p <> q -> old q m = None -> old p n = Some inode ->
    repair old p n q m (put old p n None) = None /\
    repair old p n q m (put old q m (Some inode)) = None.
  Proof.
    intros Diff Vacant Source. unfold repair.
    assert (MovedTo : staged old p n q m q m = Some inode).
    { unfold staged. now rewrite at_put. }
    assert (MovedFrom : staged old p n q m p n = None).
    { unfold staged. rewrite outside_put by now left. apply at_put. }
    split.
    - destruct (equal_graph (put old p n None) (staged old p n q m)) eqn:H;
        [ | reflexivity ].
      apply equal_graph_sound in H.
      pose proof (f_equal (fun ns => ns q m) H) as Bad.
      change (put old p n None q m = staged old p n q m q m) in Bad.
      rewrite MovedTo, outside_put, Vacant in Bad by (left; congruence).
      discriminate.
    - destruct (equal_graph (put old q m (Some inode)) (staged old p n q m)) eqn:H;
        [ | reflexivity ].
      apply equal_graph_sound in H.
      pose proof (f_equal (fun ns => ns p n) H) as Bad.
      change (put old q m (Some inode) p n = staged old p n q m p n) in Bad.
      rewrite MovedFrom, outside_put, Source in Bad by now left.
      discriminate.
  Qed.
End CrossParent.
Print Assumptions selected_exact.
Print Assumptions prepared_keeps_both_old.
Print Assumptions repair_selects_only_exact.
Print Assumptions repair_rejects_split.

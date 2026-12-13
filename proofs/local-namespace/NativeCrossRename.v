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
  (* A replacement uses the same atomic binding update. The caller must
     have checked the old victim is a distinct, last-linked regular inode.
     The two slot counts and victim retirement accompany the bindings. *)
  Record view := {
    names : namespace;
    source_entries : nat;
    destination_entries : nat;
    inode_count : nat;
    victim_links : nat;
    read_pin : Inode
  }.

  Definition replace (old : view) p n q m : view :=
    {| names := staged (names old) p n q m;
       source_entries := Nat.pred (source_entries old);
       destination_entries := destination_entries old;
       inode_count := Nat.pred (inode_count old);
       victim_links := 0;
       read_pin := read_pin old |}.

  Definition visible_view (where_ : phase) (old next : view) : view :=
    match where_ with Selected => next | _ => old end.

  Theorem selected_replacement old p n q m src victim :
    p <> q -> names old p n = Some src -> names old q m = Some victim ->
    src <> victim -> victim_links old = 1 -> read_pin old = victim ->
    let next := visible_view Selected old (replace old p n q m) in
    names next p n = None /\ names next q m = Some src /\
    source_entries next = Nat.pred (source_entries old) /\
    destination_entries next = destination_entries old /\
    inode_count next = Nat.pred (inode_count old) /\
    victim_links next = 0 /\ read_pin next = victim /\
    (forall r a, (r <> p \/ a <> n) -> (r <> q \/ a <> m) ->
     names next r a = names old r a).
  Proof.
    intros Diff Source Destination Distinct Live Pin.
    cbn [visible_view replace names source_entries destination_entries inode_count victim_links read_pin].
    unfold staged. repeat split.
    - rewrite outside_put by now left. apply at_put.
    - now rewrite at_put.
    - exact Pin.
    - intros r a P Q; rewrite (outside_put _ q m (names old p n) r a Q).
      now apply outside_put.
  Qed.

  Theorem prepared_replacement_keeps_victim old p n q m :
    visible_view Prepared old (replace old p n q m) = old.
  Proof. reflexivity. Qed.

  (* Equality here abstracts validating the complete reconstructed graph,
     not just the two edited bindings or a decrement in an inode count. *)
  Variable equal_view : view -> view -> bool.
  Hypothesis equal_view_sound : forall x y, equal_view x y = true -> x = y.
  Definition repair_replacement old p n q m candidate :=
    if equal_view candidate (replace old p n q m) then Some candidate else None.

  Theorem repair_keeps_only_exact_replacement old p n q m candidate next :
    repair_replacement old p n q m candidate = Some next ->
    next = replace old p n q m.
  Proof.
    unfold repair_replacement.
    destruct (equal_view candidate (replace old p n q m)) eqn:H; try discriminate.
    intros SelectedGraph. inversion SelectedGraph; subst. now apply equal_view_sound.
  Qed.

  Theorem repair_refuses_replacement_with_live_victim old p n q m candidate :
    victim_links candidate = 1 -> repair_replacement old p n q m candidate = None.
  Proof.
    intros Live. unfold repair_replacement.
    destruct (equal_view candidate (replace old p n q m)) eqn:H; [|reflexivity].
    apply equal_view_sound in H. now rewrite H in Live.
  Qed.
End CrossParent.
Print Assumptions selected_exact.
Print Assumptions prepared_keeps_both_old.
Print Assumptions repair_selects_only_exact.
Print Assumptions repair_rejects_split.
Print Assumptions selected_replacement.
Print Assumptions prepared_replacement_keeps_victim.
Print Assumptions repair_keeps_only_exact_replacement.
Print Assumptions repair_refuses_replacement_with_live_victim.

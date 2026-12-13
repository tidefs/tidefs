(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)

Section NativeAlias.
  Context {Name Inode Data : Type}.
  Variable name_eq : forall x y : Name, {x = y} + {x <> y}.

  Record view := {
    names : Name -> option Inode;
    links : nat;
    slots : nat;
    inodes : nat;
    payload : Data;
    open_identity : Inode
  }.

  (* Names combine the parent inode and component. Counts belong to the
     target inode and destination directory, not the source path. *)
  Definition stage old dst inode :=
    {| names := fun n => if name_eq n dst then Some inode else names old n;
       links := S (links old); slots := S (slots old); inodes := inodes old;
       payload := payload old; open_identity := open_identity old |}.

  Definition admit old dst inode live room :=
    match names old dst with
    | Some _ => None
    | None => if andb live room then Some (stage old dst inode) else None
    end.

  Definition observe (selected : bool) (old : view) (prepared : option view) :=
    match selected, prepared with true, Some next => next | _, _ => old end.

  Theorem refused_link_unchanged old dst inode live room :
    (names old dst <> None \/ live = false \/ room = false) ->
    admit old dst inode live room = None /\
    observe true old (admit old dst inode live room) = old.
  Proof.
    intros Failure. unfold admit, observe.
    destruct (names old dst), live, room; simpl in *; intuition congruence.
  Qed.

  Theorem prepared_link_unchanged old dst inode live room :
    observe false old (admit old dst inode live room) = old.
  Proof. reflexivity. Qed.

  Theorem selected_alias_exact old src dst inode :
    src <> dst -> names old src = Some inode -> names old dst = None ->
    open_identity old = inode ->
    let next := observe true old (admit old dst inode true true) in
    names next dst = Some inode /\ names next src = Some inode /\
    (forall n, n <> dst -> names next n = names old n) /\
    links next = S (links old) /\ slots next = S (slots old) /\
    inodes next = inodes old /\ payload next = payload old /\
    open_identity next = inode.
  Proof.
    intros Distinct Source Vacant Held. unfold admit. rewrite Vacant.
    simpl. repeat split.
    - destruct (name_eq dst dst); congruence.
    - destruct (name_eq src dst); congruence.
    - intros n Different. destruct (name_eq n dst); congruence.
    - exact Held.
  Qed.

  (* This checker abstracts receipt verification and equality of the exact
     replanned graph. Agreement on a name or count alone is insufficient. *)
  Variable exact : view -> view -> bool.
  Hypothesis exact_sound : forall x y, exact x y = true -> x = y.
  Definition repair old dst inode prepared :=
    if exact prepared (stage old dst inode) then Some prepared else None.

  Theorem repair_selects_exact_alias old dst inode prepared next :
    repair old dst inode prepared = Some next -> next = stage old dst inode.
  Proof.
    unfold repair. destruct (exact prepared (stage old dst inode)) eqn:H;
      try discriminate. intros Selected. inversion Selected; subst.
    now apply exact_sound.
  Qed.

  Theorem repair_refuses_missing_link_increment old dst inode prepared :
    links prepared = links old -> repair old dst inode prepared = None.
  Proof.
    intros Bad. unfold repair.
    destruct (exact prepared (stage old dst inode)) eqn:H; [|reflexivity].
    apply exact_sound in H. rewrite H in Bad.
    change (S (links old) = links old) in Bad. exfalso.
    assert (NoCycle : forall n : nat, S n <> n).
    { intro n; induction n as [|n IH]; [discriminate|].
      intros Eq; injection Eq as Eq; now apply IH. }
    now apply (NoCycle _ Bad).
  Qed.
End NativeAlias.
Print Assumptions refused_link_unchanged.
Print Assumptions prepared_link_unchanged.
Print Assumptions selected_alias_exact.
Print Assumptions repair_selects_exact_alias.
Print Assumptions repair_refuses_missing_link_increment.

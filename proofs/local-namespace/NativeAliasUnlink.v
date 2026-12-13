(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)

From Coq Require Import Arith.PeanoNat Bool.Bool Lia.

Section NativeAliasUnlink.
  Context {Name Inode Data Allocation : Type}.
  Variable name_eq : forall x y : Name, {x = y} + {x <> y}.
  Variable inode_eq : forall x y : Inode, {x = y} + {x <> y}.

  Record view := {
    names : Name -> option Inode;
    links : nat;
    slots : nat;
    allocation : Allocation;
    payload : Data;
    open_identity : Inode
  }.

  (* Names combine parent identity and component; slots counts entries in
     the edited parent. Link count belongs to the target inode. *)
  Definition stage old removed :=
    {| names := fun n => if name_eq n removed then None else names old n;
       links := Nat.pred (links old); slots := Nat.pred (slots old);
       allocation := allocation old; payload := payload old;
       open_identity := open_identity old |}.

  Definition admit old removed target ready :=
    match names old removed with
    | Some found =>
        if inode_eq found target
        then if ready && (1 <? links old) && (0 <? slots old)
             then Some (stage old removed) else None
        else None
    | None => None
    end.

  Definition observe (selected : bool) (old : view) (prepared : option view) :=
    match selected, prepared with true, Some next => next | _, _ => old end.

  Theorem refused_alias_unlink_unchanged old removed target ready :
    (names old removed <> Some target \/ links old <= 1 \/ ready = false) ->
    admit old removed target ready = None.
  Proof.
    intros Failure. unfold admit.
    destruct (names old removed) as [found|] eqn:Bound; [|reflexivity].
    destruct (inode_eq found target) as [Equal|]; [subst found|reflexivity].
    destruct Failure as [Wrong | [Last | Unready]]; try congruence.
    - apply (proj2 (Nat.ltb_ge 1 (links old))) in Last. rewrite Last.
      now destruct ready.
    - now rewrite Unready.
  Qed.

  Theorem prepared_alias_unlink_invisible old removed target ready :
    observe false old (admit old removed target ready) = old.
  Proof. reflexivity. Qed.

  Theorem selected_alias_unlink_exact old removed survivor target :
    survivor <> removed -> names old removed = Some target ->
    names old survivor = Some target -> open_identity old = target ->
    1 < links old -> 0 < slots old ->
    let next := observe true old (admit old removed target true) in
    names next removed = None /\ names next survivor = Some target /\
    (forall n, n <> removed -> names next n = names old n) /\
    S (links next) = links old /\ 0 < links next /\ S (slots next) = slots old /\
    allocation next = allocation old /\ payload next = payload old /\
    open_identity next = target.
  Proof.
    intros Apart Removed Survivor Held Links Slots.
    unfold admit. rewrite Removed.
    destruct (inode_eq target target); [|congruence].
    rewrite (proj2 (Nat.ltb_lt _ _) Links), (proj2 (Nat.ltb_lt _ _) Slots).
    simpl. repeat split.
    - destruct (name_eq removed removed); congruence.
    - destruct (name_eq survivor removed); congruence.
    - intros n Outside. destruct (name_eq n removed); congruence.
    - destruct (links old); [inversion Links|reflexivity].
    - destruct (links old) as [|[|n]]; simpl; lia.
    - destruct (slots old); [inversion Slots|reflexivity].
    - exact Held.
  Qed.

  (* Linux samples write access under the mount's I/O mutex. The
     authenticated resident projection, not the sampled Linux link count,
     decides which publication path that access may enter. *)
  Definition keeps_inode (directory : bool) (old_links : nat) : bool :=
    negb directory && (1 <? old_links).

  Definition permits_remove directory old_links (write_access : bool) : bool :=
    negb write_access || keeps_inode directory old_links.

  Theorem writer_cannot_enter_detach directory old_links :
    keeps_inode directory old_links = false ->
    permits_remove directory old_links true = false.
  Proof. exact (fun NotKept => NotKept). Qed.

  Theorem clean_writer_alias_removal old removed survivor target :
    survivor <> removed -> names old removed = Some target ->
    names old survivor = Some target -> open_identity old = target ->
    1 < links old -> 0 < slots old ->
    let next := observe true old (admit old removed target true) in
    permits_remove false (links old) true = true /\
    names next removed = None /\ names next survivor = Some target /\
    0 < links next /\ allocation next = allocation old /\
    payload next = payload old /\ open_identity next = target.
  Proof.
    intros Apart Removed Survivor Held Links Slots.
    pose proof (selected_alias_unlink_exact old removed survivor target
      Apart Removed Survivor Held Links Slots) as Exact.
    split.
    - unfold permits_remove, keeps_inode; simpl. now apply Nat.ltb_lt.
    - cbv zeta in Exact. tauto.
  Qed.

  Theorem ineligible_base_cannot_stage_alias old removed target :
    admit old removed target false = None /\
    observe true old (admit old removed target false) = old.
  Proof.
    assert (admit old removed target false = None) as Refused.
    { apply refused_alias_unlink_unchanged. now right; right. }
    now rewrite Refused.
  Qed.

  (* exact abstracts the authenticated replan, not a check of counts alone. *)
  Variable exact : view -> view -> bool.
  Hypothesis exact_sound : forall x y, exact x y = true -> x = y.
  Definition repair old removed target prepared :=
    match admit old removed target true with
    | Some next => if exact prepared next then Some prepared else None
    | None => None
    end.

  Theorem repair_selects_only_exact_unlink old removed target prepared next :
    repair old removed target prepared = Some next ->
    admit old removed target true = Some next /\ next = stage old removed.
  Proof.
    unfold repair. destruct (admit old removed target true) as [plan|] eqn:Plan;
      try discriminate. destruct (exact prepared plan) eqn:Eq; try discriminate.
    intros Selected. injection Selected as Selected. subst next.
    apply exact_sound in Eq. subst prepared. split; [reflexivity|].
    unfold admit in Plan.
    destruct (names old removed) as [i|]; [|discriminate].
    destruct (inode_eq i target); [|discriminate].
    destruct (true && (1 <? links old) && (0 <? slots old)); congruence.
  Qed.

  Theorem repair_refuses_undecremented_count old removed target prepared :
    links prepared = links old -> repair old removed target prepared = None.
  Proof.
    intro Bad. destruct (repair old removed target prepared) as [next|] eqn:Repair;
      [|reflexivity].
    assert (next = prepared) as Same.
    { unfold repair in Repair. destruct (admit old removed target true) as [plan|];
        [destruct (exact prepared plan)|]; congruence. }
    subst next. apply repair_selects_only_exact_unlink in Repair as [Plan Match].
    rewrite Match in Bad. change (Nat.pred (links old) = links old) in Bad.
    destruct (links old) eqn:Count.
    - unfold admit in Plan. rewrite Count in Plan.
      destruct (names old removed) as [i|]; [destruct (inode_eq i target)|]; discriminate.
    - simpl in Bad. lia.
  Qed.
End NativeAliasUnlink.

Print Assumptions refused_alias_unlink_unchanged.
Print Assumptions prepared_alias_unlink_invisible.
Print Assumptions selected_alias_unlink_exact.
Print Assumptions repair_selects_only_exact_unlink.
Print Assumptions repair_refuses_undecremented_count.
Print Assumptions writer_cannot_enter_detach.
Print Assumptions clean_writer_alias_removal.
Print Assumptions ineligible_base_cannot_stage_alias.

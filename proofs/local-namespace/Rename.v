(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
(* One directory. The source name has resolved, both components are valid,
   and the writer is admitted. No assumption that different names are different files. *)
Inductive mode := Replace | NoReplace | Exchange.
Inductive destination := Vacant | Same | Distinct.
Inductive action := Missing | Exists | Keep | Move | Swap.

(* Service specification in terms of actual inode identities, not table indices. *)
Section Contract.
Context {Inode : Type}.
Inductive allowed : mode -> Inode -> option Inode -> action -> Prop :=
| exchange_missing s : allowed Exchange s None Missing
| occupied s d : allowed NoReplace s (Some d) Exists
| same_inode m s : m <> NoReplace -> allowed m s (Some s) Keep
| new_name m s : m <> Exchange -> allowed m s None Move
| overwrite s d : s <> d -> allowed Replace s (Some d) Move
| exchange_two s d : s <> d -> allowed Exchange s (Some d) Swap.
End Contract.

Definition plan m dst :=
  match m, dst with
  | Exchange, Vacant => Missing
  | NoReplace, Same | NoReplace, Distinct => Exists
  | _, Same => Keep
  | Exchange, Distinct => Swap
  | _, _ => Move
  end.

Section Refinement.
Context {Name Inode : Type}.
Variable same_name : forall x y : Name, {x = y} + {x <> y}.
Variable same_inode_id : forall x y : Inode, {x = y} + {x <> y}.
Definition classify (s : Inode) (t : option Inode) :=
  match t with None => Vacant | Some d => if same_inode_id s d then Same else Distinct end.

Theorem plan_exact m s t a : allowed m s t a <-> plan m (classify s t) = a.
Proof.
  split.
  - intros H; destruct H; simpl; try destruct (same_inode_id _ _);
      try destruct m; simpl; congruence.
  - intro H; subst a; destruct t as [d|]; destruct m; simpl;
      try destruct (same_inode_id s d); subst; constructor; congruence.
Qed.

(* Representation of the two edits to a private directory map. The final map
   is submitted for publication, not made visible after its first edit. *)
Definition directory := Name -> option Inode.
Definition put (d : directory) k value : directory :=
  fun q => if same_name q k then value else d q.
Lemma put_here d k v : put d k v k = v.
Proof. unfold put; destruct (same_name k k); congruence. Qed.
Lemma put_elsewhere d k v q : q <> k -> put d k v q = d q.
Proof. unfold put; destruct (same_name q k); congruence. Qed.

Definition stage a (d : directory) src dst : directory :=
  match a with
  | Move => put (put d src None) dst (d src)
  | Swap => put (put d src (d dst)) dst (d src)
  | _ => d
  end.

Theorem exchange_observations d src dst s t :
  d src = Some s -> d dst = Some t ->
  let after := stage (plan Exchange (classify s (d dst))) d src dst in
  after src = Some t /\ after dst = Some s /\
  forall q, q <> src -> q <> dst -> after q = d q.
Proof.
  intros Hs Ht; rewrite Ht; cbn [classify]; destruct (same_inode_id s t) as [->|Hne].
  - cbn; auto.
  - assert (Hdiff : src <> dst) by (intro H; subst; congruence).
    cbn [plan stage]; split.
    + rewrite put_elsewhere by exact Hdiff. rewrite put_here; exact Ht.
    + split. rewrite put_here; exact Hs.
      intros q A B. rewrite !put_elsewhere by assumption. reflexivity.
Qed.

Theorem move_observations m d src dst s : d src = Some s ->
  plan m (classify s (d dst)) = Move ->
  let after := stage Move d src dst in
  after src = None /\ after dst = Some s /\
  forall q, q <> src -> q <> dst -> after q = d q.
Proof.
  intros Hs Hplan. assert (Hdiff : src <> dst).
  { intro H; subst dst; rewrite Hs in Hplan; simpl in Hplan.
    destruct (same_inode_id s s); destruct m; simpl in Hplan; congruence. }
  cbn [stage]; split.
  - rewrite put_elsewhere by exact Hdiff. apply put_here.
  - split. rewrite put_here; exact Hs.
    intros q A B. rewrite !put_elsewhere by assumption. reflexivity.
Qed.
Theorem no_change a d src dst :
  (a = Keep \/ a = Exists \/ a = Missing) -> stage a d src dst = d.
Proof. intros [H | [H | H]]; subst a; reflexivity. Qed.
End Refinement.

(* Adapter parent checks run before any rename is submitted. The engine is
   the authority for the parent attributes and the meaning of its errno. *)
Inductive parent_read := Directory | ReadFailed (errno : nat).
Inductive parent_gate := ContinueRenameChecks | RefuseRename (errno : nat).

Definition check_rename_parents (same_parent : bool) source destination : parent_gate :=
  match source with
  | ReadFailed errno => RefuseRename errno
  | Directory =>
      if same_parent then ContinueRenameChecks else
      match destination with
      | ReadFailed errno => RefuseRename errno
      | Directory => ContinueRenameChecks
      end
  end.

Theorem source_parent_error_is_preserved same_parent errno destination :
  check_rename_parents same_parent (ReadFailed errno) destination = RefuseRename errno.
Proof. reflexivity. Qed.

Theorem distinct_destination_parent_error_is_preserved errno :
  check_rename_parents false Directory (ReadFailed errno) = RefuseRename errno.
Proof. reflexivity. Qed.

Theorem continue_requires_verified_parents same_parent source destination :
  check_rename_parents same_parent source destination = ContinueRenameChecks <->
    source = Directory /\ (same_parent = false -> destination = Directory).
Proof. destruct same_parent, source, destination; simpl; intuition congruence. Qed.

Print Assumptions source_parent_error_is_preserved.
Print Assumptions distinct_destination_parent_error_is_preserved.
Print Assumptions continue_requires_verified_parents.

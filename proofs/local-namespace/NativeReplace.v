(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
Section LastLinkReplacement.
  Context {K I Data : Type}.
  Variable name_eq : forall a b : K, {a = b} + {a <> b}.
  Variable inode_eq : forall a b : I, {a = b} + {a <> b}.
  Definition names := K -> option I.
  Definition live_inodes := I -> bool.
  Definition replace (old : names) from to := fun name =>
    if name_eq name from then None
    else if name_eq name to then old from else old name.
  Definition retire (old : live_inodes) displaced := fun inode =>
    if inode_eq inode displaced then false else old inode.
  (* A selector can expose only the old or the complete exact successor.
     Recovery must independently establish equality to that successor. *)
  Definition selected (sealed : bool) (bindings : names) (inodes : live_inodes)
      from to displaced :=
    if sealed then (replace bindings from to, retire inodes displaced)
    else (bindings, inodes).
  Definition held (open_handle : bool) (body : Data) :=
    if open_handle then Some body else None.

  Theorem replace_exact bindings from to source displaced :
    from <> to -> bindings from = Some source -> bindings to = Some displaced ->
    replace bindings from to from = None /\ replace bindings from to to = Some source /\
    (forall n, n <> from -> n <> to -> replace bindings from to n = bindings n).
  Proof.
    intros Diff From To. unfold replace. split.
    - destruct (name_eq from from); congruence.
    - split.
      + destruct (name_eq to from), (name_eq to to); congruence.
      + intros n Hf Ht. destruct (name_eq n from), (name_eq n to); congruence.
  Qed.
  Theorem only_displaced_inode_retires inodes source displaced :
    source <> displaced ->
    retire inodes displaced displaced = false /\
    retire inodes displaced source = inodes source /\
    (forall n, n <> displaced -> retire inodes displaced n = inodes n).
  Proof.
    intros Diff. unfold retire. split.
    - destruct (inode_eq displaced displaced); congruence.
    - split; [destruct (inode_eq source displaced); congruence|].
      intros n H. destruct (inode_eq n displaced); congruence.
  Qed.
  Theorem unsealed_never_changes_names_or_inode_set bindings inodes from to displaced :
    selected false bindings inodes from to displaced = (bindings, inodes).
  Proof. reflexivity. Qed.
  Theorem open_pin_outlives_replacement (body : Data) inodes displaced :
    retire inodes displaced displaced = false /\ held true body = Some body /\ held false body = None.
  Proof.
    unfold retire, held. destruct (inode_eq displaced displaced); [auto|contradiction].
  Qed.
End LastLinkReplacement.
Print Assumptions replace_exact.
Print Assumptions only_displaced_inode_retires.
Print Assumptions unsealed_never_changes_names_or_inode_set.
Print Assumptions open_pin_outlives_replacement.

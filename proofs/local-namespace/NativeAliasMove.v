(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)

From Stdlib Require Import Arith.PeanoNat Bool.Bool.

Section AliasMove.
  (* A name includes its directory inode. Distinct directory inodes give
     disjoint name spaces, even when the path components agree. *)
  Context {Name Inode Payload Allocation : Type}.
  Variable name_eq : forall x y : Name, {x = y} + {x <> y}.
  Record view := {
    names : Name -> option (Inode * nat);
    links : nat;
    open_identity : Inode;
    payload : Payload;
    allocation : Allocation
  }.

  Definition move old from to child fresh :=
    {| names := fun n => if name_eq n from then None
                         else if name_eq n to then Some (child, fresh)
                         else names old n;
       links := links old; open_identity := open_identity old;
       payload := payload old; allocation := allocation old |}.

  Definition bound v n child := exists birth, names v n = Some (child, birth).
  Definition added v n child fresh := names v n = Some (child, fresh).
  Definition removed old next n child := bound old n child /\ ~ bound next n child.
  Definition unique (P : Name -> Prop) n := P n /\ forall m, P m -> m = n.
  Definition prior_births old fresh :=
    forall n i birth, names old n = Some (i, birth) -> birth < fresh.

  Theorem move_preserves_source_inode old from to child fresh :
    from <> to ->
    let next := move old from to child fresh in
    names next from = None /\ names next to = Some (child, fresh) /\
    (forall n, n <> from -> n <> to -> names next n = names old n) /\
    links next = links old /\ open_identity next = open_identity old /\
    payload next = payload old /\ allocation next = allocation old.
  Proof.
    intros Apart. cbv zeta. repeat split; simpl.
    - destruct (name_eq from from); congruence.
    - destruct (name_eq to from), (name_eq to to); congruence.
    - intros n OutsideFrom OutsideTo. destruct (name_eq n from), (name_eq n to); congruence.
  Qed.

  Theorem exact_move_identifies_one_added_and_removed_name old from to child fresh :
    from <> to -> bound old from child -> prior_births old fresh ->
    let next := move old from to child fresh in
    unique (fun n => added next n child fresh) to /\
    unique (fun n => removed old next n child) from.
  Proof.
    intros Apart Source Older. cbv zeta.
    pose proof (move_preserves_source_inode old from to child fresh Apart)
      as (From & To & Other & _).
    split; unfold unique.
    - split; [exact To|]. intros n New. unfold added in New.
      destruct (name_eq n from) as [->|OutsideFrom]; [congruence|].
      destruct (name_eq n to) as [->|OutsideTo]; [reflexivity|].
      rewrite Other in New by assumption.
      apply Older in New. now apply Nat.lt_irrefl in New.
    - split.
      + split; [exact Source|]. intros [birth Contradiction]. congruence.
      + intros n [[birth Previous] Missing].
        destruct (name_eq n from) as [->|OutsideFrom]; [reflexivity|].
        destruct (name_eq n to) as [->|OutsideTo].
        * exfalso. apply Missing. exists fresh. exact To.
        * exfalso. apply Missing. exists birth. now rewrite Other.
  Qed.

  (* Identification is not authority: require the exact verified graph and
     selector result. The indexed page walk and durable selector are outside
     this model. *)
  Definition recover (old prepared : view) identified exact selected :=
    if identified && exact && selected then prepared else old.

  Theorem recover_only_exact_move old prepared from to child fresh
      identified exact selected :
    (exact = true -> prepared = move old from to child fresh) ->
    recover old prepared identified exact selected = old \/
    (identified = true /\ exact = true /\ selected = true /\
     recover old prepared identified exact selected =
       move old from to child fresh).
  Proof.
    intro Verified. destruct identified, exact, selected; simpl;
      try (left; reflexivity). right. repeat split. now apply Verified.
  Qed.
End AliasMove.

Print Assumptions move_preserves_source_inode.
Print Assumptions exact_move_identifies_one_added_and_removed_name.
Print Assumptions recover_only_exact_move.

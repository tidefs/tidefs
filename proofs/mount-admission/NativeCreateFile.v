(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List.
Require Import NativeMkdir.
Import ListNotations.

(* Same publication protocol as mkdir, but an empty regular file has one
   link, no directory table and no data objects in the selected graph. *)
Section NativeCreateFile.
Context {Name : Type}.
Variable equal_name : forall x y : Name, {x = y} + {x <> y}.

Record Regular := regular {
  links : nat;
  length : nat;
  extents : list nat
}.
Record Image := image {
  parent : @NativeMkdir.Directory Name;
  allocated : nat -> bool;
  files : nat -> option Regular;
  directories : nat -> option (@NativeMkdir.Directory Name)
}.

Definition plan (ready : bool) (old : Image) (name : Name) (ino stamp : nat) : option Image :=
  if ready then
    match NativeMkdir.lookup equal_name name (entries (parent old)),
          allocated old ino, files old ino, directories old ino with
    | None, false, None, None =>
        Some (image (directory ((name, ino) :: entries (parent old))
                              (NativeMkdir.links (parent old)) stamp stamp)
                    (set_at (allocated old) ino true)
                    (set_at (files old) ino (Some (regular 1 0 [])))
                    (directories old))
    | _, _, _, _ => None
    end
  else None.

Theorem created_regular_is_empty_and_parent_link_count_is_unchanged ready old name ino stamp new :
  plan ready old name ino stamp = Some new ->
  NativeMkdir.lookup equal_name name (entries (parent new)) = Some ino /\
  allocated new ino = true /\ files new ino = Some (regular 1 0 []) /\
  directories new ino = None /\
  NativeMkdir.links (parent new) = NativeMkdir.links (parent old).
Proof.
  unfold plan. destruct ready; [|discriminate].
  destruct (NativeMkdir.lookup equal_name name (entries (parent old))); [discriminate|].
  destruct (allocated old ino); [discriminate|].
  destruct (files old ino); [discriminate|].
  destruct (directories old ino) eqn:E; [discriminate|].
  intros H. inversion H; subst. simpl. unfold set_at. rewrite Nat.eqb_refl.
  destruct (equal_name name name); [auto|contradiction].
Qed.

Theorem create_does_not_replace_a_name ready old name ino stamp existing :
  NativeMkdir.lookup equal_name name (entries (parent old)) = Some existing ->
  plan ready old name ino stamp = None.
Proof. intros H. unfold plan. destruct ready; [rewrite H|]; reflexivity. Qed.

Definition writable_recover (receipts_match : bool) (same : Image -> Image -> bool)
                            old witness name ino stamp : option Image :=
  if receipts_match then
    match plan true old name ino stamp with
    | Some expected => if same expected witness then Some witness else None
    | None => None
    end
  else None.

Theorem recovered_regular_requires_exact_graph same checked old witness name ino stamp found :
  (forall a b, same a b = true -> a = b) ->
  writable_recover checked same old witness name ino stamp = Some found ->
  checked = true /\ plan true old name ino stamp = Some found.
Proof.
  intros sound. unfold writable_recover. destruct checked; [|discriminate].
  destruct (plan true old name ino stamp) as [expected|]; [|discriminate].
  destruct (same expected witness) eqn:E; [|discriminate].
  intros H. inversion H; subst. apply sound in E. subst. auto.
Qed.
End NativeCreateFile.

Print Assumptions created_regular_is_empty_and_parent_link_count_is_unchanged.
Print Assumptions create_does_not_replace_a_name.
Print Assumptions recovered_regular_requires_exact_graph.

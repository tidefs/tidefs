(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List.
Import ListNotations.

(* One authenticated inline parent and one new directory. Names here denote
   decoded, legal byte names, not directory-entry offsets or encodings. *)
Section DirectoryCreation.
Context {Name : Type}.
Variable equal_name : forall x y : Name, {x = y} + {x <> y}.

Fixpoint lookup (name : Name) (entries : list (Name * nat)) : option nat :=
  match entries with
  | [] => None
  | (key, ino) :: rest => if equal_name name key then Some ino else lookup name rest
  end.

Record Directory := directory {
  entries : list (Name * nat);
  links : nat;
  mtime : nat;
  ctime : nat
}.
Record Image := image {
  parent : Directory;
  allocated : nat -> bool;
  children : nat -> option Directory
}.
Record Request := request {
  name : Name;
  birth : nat;
  stamp : nat
}.

Definition set_at {A : Type} (table : nat -> A) (key : nat) (value : A) :=
  fun index => if Nat.eqb index key then value else table index.

Definition empty_child (r : Request) : Directory :=
  directory [] 2 (stamp r) (stamp r).
Definition add_entry (old : Image) (r : Request) : Image :=
  image (directory ((name r, birth r) :: entries (parent old))
                   (S (links (parent old))) (stamp r) (stamp r))
        (set_at (allocated old) (birth r) true)
        (set_at (children old) (birth r) (Some (empty_child r))).

(* Capacity, representable attributes, exclusive custody, and the absence
   of pending writes are preflight conditions. The model does not prove
   allocation sizes, byte encoding, storage barriers, or Linux locking. *)
Definition plan (ready : bool) (old : Image) (r : Request) : option Image :=
  if ready then
    match lookup (name r) (entries (parent old)) with
    | Some _ => None
    | None => if allocated old (birth r) then None else
                match children old (birth r) with
                | Some _ => None
                | None => Some (add_entry old r)
                end
    end
  else None.

Lemma plan_exact ready old r new :
  plan ready old r = Some new ->
  ready = true /\ lookup (name r) (entries (parent old)) = None /\
  allocated old (birth r) = false /\ children old (birth r) = None /\
  new = add_entry old r.
Proof.
  unfold plan. destruct ready; [|discriminate].
  destruct (lookup (name r) (entries (parent old))); [discriminate|].
  destruct (allocated old (birth r)); [discriminate|].
  destruct (children old (birth r)); [discriminate|].
  intros H. inversion H. auto.
Qed.

Theorem one_create_publishes_all_edges ready old r new :
  plan ready old r = Some new ->
  lookup (name r) (entries (parent new)) = Some (birth r) /\
  allocated new (birth r) = true /\
  children new (birth r) = Some (empty_child r) /\
  links (parent new) = S (links (parent old)) /\
  mtime (parent new) = stamp r /\ ctime (parent new) = stamp r.
Proof.
  intros H. apply plan_exact in H. destruct H as (_ & _ & _ & _ & ->).
  simpl. unfold set_at. rewrite Nat.eqb_refl.
  destruct (equal_name (name r) (name r)); [repeat split; reflexivity|contradiction].
Qed.

Theorem one_create_preserves_other_names_and_inodes ready old r new other i :
  plan ready old r = Some new -> other <> name r -> i <> birth r ->
  lookup other (entries (parent new)) = lookup other (entries (parent old)) /\
  allocated new i = allocated old i /\ children new i = children old i.
Proof.
  intros H Hname Hino. apply plan_exact in H. destruct H as (_ & _ & _ & _ & ->).
  simpl. unfold set_at. apply Nat.eqb_neq in Hino. rewrite Hino.
  destruct (equal_name other (name r)); [contradiction|repeat split; reflexivity].
Qed.

Theorem committed_create_cannot_repeat ready old r new again :
  plan ready old r = Some new -> plan again new r = None.
Proof.
  intros H. apply one_create_publishes_all_edges in H. destruct H as (H & _).
  unfold plan. destruct again; [rewrite H|]; reflexivity.
Qed.

Inductive Stage := Before | Witness | FirstNormal | BothNormals | Readmitted | Fenced.
Inductive Step : Stage -> Stage -> Prop :=
| write_witness : Step Before Witness
| first_normal : Step Witness FirstNormal
| seal_normal : Step FirstNormal BothNormals
| verify_successor : Step BothNormals Readmitted
| fail_preparation : Step Before Fenced
| fail_first : Step Witness Fenced
| fail_second : Step FirstNormal Fenced
| fail_readmit : Step BothNormals Fenced.

(* An authenticated snapshot selects a whole graph. A fenced owner exposes
   neither graph; a cold owner must authenticate the selected state again.
   The model abstracts the storage protocol; it does not license selecting
   unauthenticated witness bytes or claiming that a failed call cannot land. *)
Definition live_view (stage : Stage) (old new : Image) : option Image :=
  match stage with
  | Before => Some old
  | Readmitted => Some new
  | _ => None
  end.
Definition may_ack (stage : Stage) : bool :=
  match stage with Readmitted => true | _ => false end.

Theorem acknowledgment_follows_seal_and_readmission from to old new :
  Step from to -> may_ack to = true ->
  from = BothNormals /\ to = Readmitted /\ live_view to old new = Some new.
Proof. intros H. destruct H; simpl; intros E; try discriminate; auto. Qed.

Theorem failed_live_owner_serves_no_namespace old new :
  may_ack Fenced = false /\ live_view Fenced old new = None.
Proof. auto. Qed.
(* Prepared placement, authenticated roots, and exact staged bytes are
   checked below the model. The same planner must reconstruct the witness
   from the old root and the operation derived from the staged graph. *)
Variable exact_bytes : Image -> Image -> bool.
Hypothesis equality_sound : forall a b, exact_bytes a b = true -> a = b.

Definition recover (receipts_match : bool) (old witness : Image)
                   (r : Request) : option Image :=
  if receipts_match then
    match plan true old r with
    | Some expected => if exact_bytes expected witness then Some witness else None
    | None => None
    end
  else None.

Theorem recovered_create_is_a_complete_admissible_transition checked old witness r next :
  recover checked old witness r = Some next ->
  checked = true /\ next = witness /\ plan true old r = Some next /\
  lookup (name r) (entries (parent next)) = Some (birth r) /\
  allocated next (birth r) = true /\
  children next (birth r) = Some (empty_child r).
Proof.
  unfold recover. destruct checked; [|discriminate].
  destruct (plan true old r) as [expected|] eqn:H; [|discriminate].
  destruct (exact_bytes expected witness) eqn:E; [|discriminate].
  intros R. apply equality_sound in E. subst expected. inversion R. subst next.
  pose proof (one_create_publishes_all_edges _ _ _ _ H)
    as (L & A & C & _). repeat split; assumption || reflexivity.
Qed.

Theorem corrupt_receipts_cannot_seal old witness r : recover false old witness r = None.
Proof. reflexivity. Qed.
End DirectoryCreation.

Print Assumptions plan_exact.
Print Assumptions one_create_publishes_all_edges.
Print Assumptions one_create_preserves_other_names_and_inodes.
Print Assumptions committed_create_cannot_repeat.
Print Assumptions acknowledgment_follows_seal_and_readmission.
Print Assumptions failed_live_owner_serves_no_namespace.
Print Assumptions recovered_create_is_a_complete_admissible_transition.
Print Assumptions corrupt_receipts_cannot_seal.

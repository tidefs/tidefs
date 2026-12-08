(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat Bool String.
Require Xattr.
Import ListNotations.
Local Open Scope string_scope.
Local Open Scope list_scope.

Inductive kind := Regular | Directory | Symlink | Block | Character | Fifo.
Inductive namespace := User | Trusted.
Definition admitted kind ns :=
  match ns, kind with User, Regular | User, Directory | Trusted, _ => true | _, _ => false end.

Definition value := list nat.
Definition inode_table := @Xattr.table value.
Definition key ns suffix := (match ns with User => 0 | Trusted => 3 end) + suffix.
Definition edit kind ns s k (op : @Xattr.edit value) :=
  if admitted kind ns then Xattr.change s (Some (key ns k)) op true
  else (Some Xattr.Denied, s).

Theorem unadmitted_keeps_inode kind ns s k op : admitted kind ns = false ->
  edit kind ns s k op = (Some Xattr.Denied, s).
Proof. unfold edit; now intros ->. Qed.

Theorem empty_is_present kind ns s k : admitted kind ns = true ->
  snd (edit kind ns s k (Xattr.SetValue Xattr.Upsert [])) (key ns k) = Some [].
Proof.
  unfold edit; intros ->. rewrite Xattr.set_changes_only_one, Nat.eqb_refl. reflexivity.
Qed.

Definition steps : list (nat * @Xattr.edit value) := [
  (0, Xattr.SetValue Xattr.Upsert []);
  (0, Xattr.SetValue Xattr.Upsert [186; 190]);
  (1, Xattr.SetValue Xattr.Upsert [222; 173; 190; 239]);
  (2, Xattr.SetValue Xattr.Upsert [222; 250; 206]);
  (1, Xattr.SetValue Xattr.Upsert [222; 175]);
  (1, Xattr.SetValue Xattr.Upsert [222; 202; 222]);
  (1, Xattr.SetValue Xattr.Upsert []);
  (1, Xattr.SetValue Xattr.Upsert [202; 254]);
  (1, Xattr.Remove)].

Fixpoint snapshots kind ns (s : inode_table) (ops : list (nat * @Xattr.edit value)) :=
  match ops with
  | [] => []
  | (k, op) :: rest =>
      let '(status, next) := edit kind ns s k op in
      (status, map next (seq 0 6)) :: snapshots kind ns next rest
  end.
Definition final_inode kind :=
  fold_left (fun s '(k, op) => snd (edit kind Trusted s k op)) steps
    (fold_left (fun s '(k, op) => snd (edit kind User s k op)) steps Xattr.vacant).

(* Addresses are path/inode slots paired with keys. A physical dump lists
   canonical paths; a logical view can name a directory child by an alias.
   A link itself still denotes its own inode (getfattr -h). *)
Definition address := (nat * nat)%type.
Definition table := address -> option value.
Definition entry := (address * value)%type.
Definition address_eqb '(p,k) '(q,l) := (p =? q)%nat && (k =? l)%nat.
Lemma address_eqb_exact a b : address_eqb a b = true <-> a = b.
Proof. destruct a,b; cbn; rewrite andb_true_iff, !Nat.eqb_eq; intuition congruence. Qed.

Fixpoint capture (keys : list address) (s : table) : list entry :=
  match keys with
  | [] => []
  | k :: rest =>
      match s k with Some v => (k,v) :: capture rest s | None => capture rest s end
  end.
Fixpoint restore (saved : list entry) (existing : table) : table :=
  match saved with
  | [] => existing
  | (k,v) :: rest => fun sought =>
      if address_eqb k sought then Some v else restore rest existing sought
  end.

(* No uniqueness assumption: duplicate selected addresses agree because all
   captured values came from the same observation. *)
Theorem restore_capture_at keys source existing address :
  restore (capture keys source) existing address =
  if existsb (address_eqb address) keys
  then match source address with Some v => Some v | None => existing address end
  else existing address.
Proof.
  induction keys as [|k ks IH]; [reflexivity|].
  cbn [capture existsb]. destruct (address_eqb address k) eqn:E.
  - apply address_eqb_exact in E; subst. destruct (source k) eqn:S; cbn [restore].
    + assert (R : address_eqb k k = true) by now apply address_eqb_exact.
      now rewrite R.
    + rewrite IH. now destruct (existsb (address_eqb k) ks).
  - destruct (source k); [cbn [restore]|exact IH].
    destruct (address_eqb k address) eqn:D; [apply address_eqb_exact in D; subst|exact IH].
    assert (R : address_eqb address address = true) by now apply address_eqb_exact.
    congruence.
Qed.

Theorem exact_on_rebuilt_tree keys source address : In address keys ->
  restore (capture keys source) (fun _ => None) address = source address.
Proof.
  intros H; rewrite restore_capture_at.
  assert (E : existsb (address_eqb address) keys = true).
  { apply existsb_exists. exists address; split; [exact H|now apply address_eqb_exact]. }
  rewrite E. now destruct (source address).
Qed.

Definition fixture : list (string * kind) :=
  [("reg", Regular); ("dir", Directory); ("lnk", Symlink);
   ("dev/b", Block); ("dev/c", Character); ("dev/p", Fifo)].
Definition labels := ["user.name";"user.name2";"user.name3";
  "trusted.name";"trusted.name2";"trusted.name3";
  "user.1";"user.x";"trusted.9";"trusted.a"].
Definition physical := map fst fixture ++
  ["descend";"descend/down";"descend/down/here";"here";"here/up";"here/up/ascend"].
Definition tree : table := fun '(p,k) =>
  match nth_error fixture p with
  | Some (_, kind) => final_inode kind k
  | None => if (p <? 9)%nat then
      match k with 6 => Some [50;51] | 7 => Some [121;122] | _ => None end
    else if (p <? 12)%nat then
      match k with 8 => Some [56;55] | 9 => Some [98;99] | _ => None end else None
  end.
Definition physical_keys := flat_map (fun p => map (fun k => (p,k)) (seq 0 10)) (seq 0 12).
Definition rebuilt : table := restore (capture physical_keys tree) (fun _ => None).
Definition visible (follow : bool) :=
  combine physical (seq 0 12) ++ if follow then [("descend/and/ascend",11)] else [].
Definition view follow (s : table) :=
  flat_map (fun '(name,p) =>
    map (fun '((_,k),v) => (name, nth k labels "", v))
      (capture (map (fun k => (p,k)) (seq 0 10)) s)) (visible follow).

Example restored_view : view false rebuilt = view false tree.
Proof. reflexivity. Qed.
Example restored_follow_view : view true rebuilt = view true tree.
Proof. reflexivity. Qed.

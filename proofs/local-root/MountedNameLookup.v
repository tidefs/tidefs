(* A committed cold directory may be recovered on demand. A resident directory
   is already authoritative, including a negative name lookup. Fetching the
   selected inode's metadata is independent of its own child listing. *)
From Coq Require Import List.
Import ListNotations.

Section Lookup.
  Context {Name Inode Metadata : Type}.
  Variable equal : Name -> Name -> bool.
  Definition Directory := list (Name * Inode).

  Fixpoint find (name : Name) (entries : Directory) : option Inode :=
    match entries with
    | [] => None
    | (key, inode) :: rest => if equal name key then Some inode else find name rest
    end.

  Definition select (live : option Directory) (cold : Directory) (name : Name) :=
    match live with Some entries => find name entries | None => find name cold end.

  Definition attributes (metadata : Inode -> option Metadata)
      (live : option Directory) (cold : Directory) (name : Name) :=
    match select live cold name with Some inode => metadata inode | None => None end.

  Theorem resident_miss_never_uses_cold_directory : forall live cold name,
      find name live = None -> select (Some live) cold name = None.
  Proof. intros; assumption. Qed.

  Theorem resident_lookup_is_exact : forall live cold name inode,
      find name live = Some inode -> select (Some live) cold name = Some inode.
  Proof. intros; assumption. Qed.

  Theorem cold_lookup_is_preserved : forall cold name,
      select None cold name = find name cold.
  Proof. reflexivity. Qed.

  (* Metadata lookup has no child-list input; model the old projection for
     a resolved inode as reading metadata after discarding its copied map. *)
  Definition old_projection (metadata : Inode -> option Metadata)
      (children : Inode -> Directory) (inode : Inode) :=
    fst (metadata inode, children inode).

  Theorem discard_child_copy_preserves_attributes : forall metadata children live cold name inode,
      select live cold name = Some inode ->
      attributes metadata live cold name = old_projection metadata children inode.
  Proof. intros metadata children live cold name inode H; unfold attributes; rewrite H; reflexivity. Qed.
End Lookup.

Print Assumptions resident_miss_never_uses_cold_directory.
Print Assumptions resident_lookup_is_exact.
Print Assumptions cold_lookup_is_preserved.
Print Assumptions discard_child_copy_preserves_attributes.

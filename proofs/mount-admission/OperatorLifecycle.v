(* Operator entrypoints select a route before any member or owner is touched. *)
Inductive MountEntry := BareDirectoryMount | PoolBackedMount.
Inductive MountRoute := Rejected | PoolOwnerPath.

Definition mount_route entry :=
  match entry with
  | BareDirectoryMount => Rejected
  | PoolBackedMount => PoolOwnerPath
  end.

Theorem retired_mount_has_no_route : mount_route BareDirectoryMount = Rejected.
Proof. reflexivity. Qed.

Theorem pool_backed_mount_retains_owner_path :
  mount_route PoolBackedMount = PoolOwnerPath.
Proof. reflexivity. Qed.

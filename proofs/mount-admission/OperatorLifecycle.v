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

(* The launcher waits for a response bound to the exact child, Pool and
   mountpoint. A label or an unrelated reachable owner is not readiness. *)
Definition import_ready (exact_owner matched_mount : bool) :=
  andb exact_owner matched_mount.

Theorem mounted_import_requires_exact_owner_and_mount owner mounted :
  import_ready owner mounted = true -> owner = true /\ mounted = true.
Proof. now destruct owner, mounted. Qed.

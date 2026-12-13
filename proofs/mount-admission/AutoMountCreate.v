(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.

(* This is admission to side effects, not a proof of later mount success.
   available comes from the same compiled Pool policy check as mount. *)
Inductive mode := Mount | Exported.
Inductive decision := Refuse | Create (automatic : bool).
Definition admit (requested : mode) (available : bool) :=
  match requested with
  | Exported => Create false
  | Mount => if available then Create true else Refuse
  end.

Inductive next : decision -> bool -> bool -> Prop :=
| SideEffectFreeRefusal : next Refuse false false
| CreateMembers automatic : next (Create automatic) automatic true.

Theorem unavailable_mount_has_no_create_effects mount_started members_written :
  next (admit Mount false) mount_started members_written ->
  mount_started = false /\ members_written = false.
Proof. simpl; intros H; inversion H; auto. Qed.

Theorem exported_creation_does_not_require_mount_support available :
  next (admit Exported available) false true.
Proof. constructor. Qed.

(* Live named creation has two authorities: the parent's namespace and the
   new dataset's catalog entry. A verified directory barrier establishes
   each required edge before the catalog may select the new entry. *)
Definition parent_namespace_ready (valid leaf_synced needs_ancestor ancestor_synced : bool) :=
  valid && leaf_synced && (negb needs_ancestor || ancestor_synced).

Inductive named_create : bool -> bool -> bool -> Prop :=
| ParentRefused : named_create false false false
| CatalogRefused : named_create true false false
| AttachRefused : named_create true true false
| NamedMounted : named_create true true true.

Theorem failed_parent_sync_does_not_select_catalog valid needs_ancestor ancestor_synced selected mounted :
  named_create (parent_namespace_ready valid false needs_ancestor ancestor_synced) selected mounted ->
  selected = false /\ mounted = false.
Proof. unfold parent_namespace_ready. destruct valid; cbn; intros H; inversion H; auto. Qed.

Theorem new_catalog_entry_has_recoverable_parent valid leaf_synced needs_ancestor ancestor_synced mounted :
  named_create (parent_namespace_ready valid leaf_synced needs_ancestor ancestor_synced) true mounted ->
  valid = true /\ leaf_synced = true /\ (needs_ancestor = true -> ancestor_synced = true).
Proof. destruct valid, leaf_synced, needs_ancestor, ancestor_synced; cbn; intros H; inversion H; auto. Qed.

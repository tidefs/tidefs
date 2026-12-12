(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import Bool.Bool.

Inductive DriverChoice := BuiltIn | MatchingModule.

(* The new VM starts with the shipped kernel and devtmpfs. The fixture's
   character-device test and insmod exit status are boundary observations.
   Successful startup is not grant admission, proof of kernel behavior,
   or a substitute for attached-device readback. *)
Definition may_start_holder (driver : DriverChoice)
    (module_loaded control_is_char : bool) : bool :=
  match driver with
  | BuiltIn => control_is_char
  | MatchingModule => module_loaded && control_is_char
  end.

Theorem no_control_no_holder : forall driver loaded,
  may_start_holder driver loaded false = false.
Proof. intros [] []; reflexivity. Qed.

Theorem module_failure_refuses_even_if_control_exists : forall control,
  may_start_holder MatchingModule false control = false.
Proof. reflexivity. Qed.

Theorem built_in_starts_without_external_module :
  may_start_holder BuiltIn false true = true.
Proof. reflexivity. Qed.

Theorem successful_module_and_control_allow_holder :
  may_start_holder MatchingModule true true = true.
Proof. reflexivity. Qed.

From Coq Require Import Lists.List.
Import ListNotations.

Inductive Link := KernelVirtual | PrivateVirtio | OtherDevice.
Definition is_device (link : Link) : bool :=
  match link with KernelVirtual => false | _ => true end.
Definition may_configure_network (links : list Link) : bool :=
  match filter is_device links with
  | [PrivateVirtio] => true
  | _ => false
  end.

Theorem network_requires_only_one_virtio_device : forall links,
  may_configure_network links = true -> filter is_device links = [PrivateVirtio].
Proof.
  intros links. unfold may_configure_network.
  destruct (filter is_device links) as [|[] [|? ?]]; simpl; congruence.
Qed.

Theorem virtual_link_does_not_change_admission : forall links,
  may_configure_network (KernelVirtual :: links) = may_configure_network links.
Proof. reflexivity. Qed.

(* The fixture observes module insertion, link creation, the configured
   GID, and the active userspace port. It does not infer a live data path
   or grant from any of those startup observations. *)
Definition may_start_rxe (driver : DriverChoice)
    (modules_loaded link_added gid_present provider_active : bool) : bool :=
  match driver with
  | BuiltIn => link_added && gid_present && provider_active
  | MatchingModule => modules_loaded && link_added && gid_present && provider_active
  end.

Theorem rxe_start_requires_live_link_gid_and_provider : forall choice m l g p,
  may_start_rxe choice m l g p = true -> l = true /\ g = true /\ p = true.
Proof. intros [] [] [] [] []; simpl; intuition discriminate. Qed.

Theorem rxe_module_failure_refuses : forall l g p,
  may_start_rxe MatchingModule false l g p = false.
Proof. reflexivity. Qed.

Theorem built_in_rxe_starts_without_external_modules :
  may_start_rxe BuiltIn false true true true = true.
Proof. reflexivity. Qed.

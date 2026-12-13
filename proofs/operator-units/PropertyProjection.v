(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Bool.

Section projection.
Context {Name Value : Type}.
Variable equal : Name -> Name -> bool.
Definition select (key : option Name) (rows : list (Name * option Value)) :=
  match key with None => rows | Some k => filter (fun row => equal k (fst row)) rows end.

Theorem one_is_a_filter_of_all : forall name rows,
  select (Some name) rows = filter (fun row => equal name (fst row)) (select None rows).
Proof. reflexivity. Qed.

(* With no matching measurement, a nullable value stays absent; no receive
   path can turn unavailability into a fabricated count of zero. *)
Definition measure (attached : bool) (existing : option Value) :=
  if attached then existing else None.
Theorem no_owner_means_unavailable : forall value, measure false value = None.
Proof. reflexivity. Qed.
End projection.

Section member.
Context {Guid Value : Type}.
Variable equal : Guid -> Guid -> bool.
Hypothesis equality_is_exact : forall a b, equal a b = true -> a = b.

Definition for_member (guid : Guid) (present : bool) (observations : list (Guid * Value)) :=
  if present then find (fun row => equal guid (fst row)) observations else None.

Theorem no_fallback_to_another_member : forall guid present rows measured_guid value,
  for_member guid present rows = Some (measured_guid, value) -> guid = measured_guid.
Proof.
  intros guid present rows measured_guid value H.
  unfold for_member in H; destruct present; try discriminate.
  apply find_some in H as [_ H]; now apply equality_is_exact in H.
Qed.

Theorem absent_member_never_has_observations : forall guid rows,
  for_member guid false rows = None.
Proof. reflexivity. Qed.
End member.

Section OfflineVolume.
Context {Geometry : Type}.

(* Admission and committed geometry are observations, not claims about the
   filesystem or the decoder. A volume property lookup needs neither a live
   owner nor a filesystem root when it can read the claimed exported Pool. *)
Definition offline_geometry
    (claimed exported exact_roster read_only : bool)
    (selected_volume : option Geometry) :=
  if claimed && exported && exact_roster && read_only
  then selected_volume else None.

Theorem offline_geometry_requires_the_claimed_selection c e r ro selected geometry :
  offline_geometry c e r ro selected = Some geometry ->
  c = true /\ e = true /\ r = true /\ ro = true /\ selected = Some geometry.
Proof. destruct c, e, r, ro; simpl; intuition discriminate. Qed.

Theorem selected_volume_geometry_is_available_without_a_filesystem selected :
  offline_geometry true true true true selected = selected.
Proof. reflexivity. Qed.
End OfflineVolume.

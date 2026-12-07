From Stdlib Require Import Bool.Bool.

(* Linux/feature gates describe command availability, not caller authority. *)
Definition enabled linux block_volume := andb linux block_volume.
Definition admitted linux block_volume local_authority :=
  andb (enabled linux block_volume) local_authority.

Theorem no_unavailable_admission : forall linux block_volume local_authority,
  admitted linux block_volume local_authority = true ->
  enabled linux block_volume = true.
Proof. unfold admitted; intros; now apply andb_true_iff in H as [? ?]. Qed.

Theorem preserves_local_guard : forall linux block_volume,
  admitted linux block_volume false = false.
Proof. intros; unfold admitted; apply andb_false_r. Qed.

Print Assumptions no_unavailable_admission.
Print Assumptions preserves_local_guard.

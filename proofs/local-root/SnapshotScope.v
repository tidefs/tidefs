(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.
Require Import RetainedSnapshotScrub.

(* Under one catalog turn, the runtime routes a confirmed filesystem to its
   own engine, or admits a volume scrub. Only on admission error does the
   owner re-read the source kind under that same turn. An unavailable turn
   supplies no source authority. A scope identifies the subject, not a pass. *)
Inductive Kind := File | Volume | Unknown.
Inductive Admission := NoTurn | RouteFile | PinnedVolume | Refused (under_same_turn : Kind).
Inductive Scope := FilesystemEngine | NamedVolumeSnapshot | Unresolved.
Definition report_scope turn :=
  match turn with
  | RouteFile => FilesystemEngine
  | PinnedVolume | Refused Volume => NamedVolumeSnapshot
  | _ => Unresolved
  end.

Theorem no_volume_scope_without_its_own_authority turn :
  report_scope turn = NamedVolumeSnapshot <->
  turn = PinnedVolume \/ turn = Refused Volume.
Proof. destruct turn as [| | |[| |]]; cbn; intuition discriminate. Qed.

Example known_volume_can_report_scope_without_a_pass :
  report_scope (Refused Volume) = NamedVolumeSnapshot /\
  fst (finish_live_scrub None (fun _ => true) 0) = Failed.
Proof. now split. Qed.

Example unknown_and_filesystem_refusals_do_not_become_volume_reports :
  report_scope NoTurn = Unresolved /\ report_scope (Refused Unknown) = Unresolved /\
  report_scope (Refused File) = Unresolved.
Proof. repeat split; reflexivity. Qed.

Print Assumptions no_volume_scope_without_its_own_authority.
Print Assumptions known_volume_can_report_scope_without_a_pass.
Print Assumptions unknown_and_filesystem_refusals_do_not_become_volume_reports.

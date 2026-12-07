(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
(* Root admission only: None is a missing catalog root, Some None is a
   catalog root without committed state. A selected root still needs its
   independent authentication and recovery checks. *)
Section Admission.
Context {Root Disk : Type}.
Inductive reason := MissingCanonical | MissingCommitted.
Inductive decision := Refuse (r : reason) | Select (root : Root) | Provision.
Definition choose (read_only : bool) (observed : option (option Root)) :=
  match observed with
  | None => if read_only then Refuse MissingCanonical else Provision
  | Some None => if read_only then Refuse MissingCommitted else Provision
  | Some (Some root) => Select root
  end.
Variable provision : Disk -> Disk.
Definition effect (d : decision) (before : Disk) :=
  match d with Provision => provision before | _ => before end.
Theorem readonly_no_provision observed before :
  choose true observed <> Provision /\ effect (choose true observed) before = before.
Proof. destruct observed as [[root|]|];simpl;split;congruence. Qed.
Theorem missing_canonical_exact observed :
  choose true observed = Refuse MissingCanonical <-> observed = None.
Proof. destruct observed as [[root|]|];simpl;split;congruence. Qed.
Theorem missing_committed_exact observed :
  choose true observed = Refuse MissingCommitted <-> observed = Some None.
Proof. destruct observed as [[root|]|];simpl;split;congruence. Qed.
Theorem existing_root_exact observed root :
  choose true observed = Select root <-> observed = Some (Some root).
Proof. destruct observed as [[r|]|];simpl;split;congruence. Qed.
End Admission.

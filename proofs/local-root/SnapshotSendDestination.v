(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)

(* Destination admission is independent of the source. When remote output
   is selected, a local copy remains optional. *)
Inductive destination (Path Address : Type) :=
  | File (path : Path)
  | Remote (address : Address) (copy : option Path).
Arguments File {Path Address} _.
Arguments Remote {Path Address} _ _.

Definition admit {Path Address : Type} (output : option Path)
    (remote : option Address) : option (destination Path Address) :=
  match remote, output with
  | Some address, copy => Some (Remote address copy)
  | None, Some path => Some (File path)
  | None, None => None
  end.

Definition discover {Path Address Result : Type} (output : option Path)
    (remote : option Address) (read_source : destination Path Address -> Result) : option Result :=
  option_map read_source (admit output remote).

Theorem no_destination_never_selects_source {Path Address Result : Type}
    (read_source : destination Path Address -> Result) :
  discover None None read_source = None.
Proof. reflexivity. Qed.

Theorem file_only_is_admitted {Path Address : Type} (path : Path) :
  @admit Path Address (Some path) None = Some (File path).
Proof. reflexivity. Qed.

Theorem remote_retains_optional_file_copy {Path Address : Type}
    (address : Address) (copy : option Path) :
  admit copy (Some address) = Some (Remote address copy).
Proof. reflexivity. Qed.

(* ENOENT on the final path does not prove that the parent exists. This
   check precedes source discovery; it does not reserve the destination. *)
Definition discover_for_new_output {Result : Type} (absent parent_directory : bool)
    (read_source : unit -> Result) : option Result :=
  if andb absent parent_directory then Some (read_source tt) else None.

Theorem no_output_parent_never_selects_source {Result : Type} absent
    (read_source : unit -> Result) :
  discover_for_new_output absent false read_source = None.
Proof. now destruct absent. Qed.

Theorem vacant_file_in_directory_admits_source {Result : Type} (read_source : unit -> Result) :
  discover_for_new_output true true read_source = Some (read_source tt).
Proof. reflexivity. Qed.

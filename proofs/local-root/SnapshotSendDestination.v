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

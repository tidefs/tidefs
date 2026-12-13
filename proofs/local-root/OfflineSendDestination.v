(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)

(* The filesystem decides whether the destination exists at exclusive open.
   A direct member path, a hard link, and a symlink all occupy a name. None
   grants the sender permission to write through that name. *)
Definition create_stream {File : Type} (destination : option File) (stream : File)
    : bool * option File :=
  match destination with
  | Some existing => (false, Some existing)
  | None => (true, Some stream)
  end.

Theorem existing_destination_is_never_replaced {File : Type} (existing stream : File) :
  create_stream (Some existing) stream = (false, Some existing).
Proof. reflexivity. Qed.

Theorem only_a_new_destination_accepts_a_stream {File : Type} (destination : option File)
    (stream : File) : fst (create_stream destination stream) = true -> destination = None.
Proof. destruct destination; simpl; congruence. Qed.

Print Assumptions existing_destination_is_never_replaced.
Print Assumptions only_a_new_destination_accepts_a_stream.

(* The initial name check is advisory. Only the publisher sees whether
   the destination is still free when it makes the stream visible. *)
Definition may_read_source {File : Type} (destination : option File) : bool :=
  match destination with Some _ => false | None => true end.

Theorem occupied_destination_skips_source {File : Type} (existing : File) :
  may_read_source (Some existing) = false.
Proof. reflexivity. Qed.

Theorem preflight_does_not_authorize_replacing_a_later_entry
    {File : Type} (late stream : File) :
  may_read_source (@None File) = true /\
  create_stream (Some late) stream = (false, Some late).
Proof. split; reflexivity. Qed.

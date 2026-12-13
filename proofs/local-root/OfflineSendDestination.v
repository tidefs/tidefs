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

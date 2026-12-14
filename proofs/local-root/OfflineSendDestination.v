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

(* The private file can grow while the import claim is held. Exposing its
   final name requires a complete stage and release of the source claim. *)
Definition publish_inspected {File : Type} (claim_held : bool)
    (stage destination : option File) : bool * option File :=
  match claim_held, stage with
  | false, Some complete => create_stream destination complete
  | _, _ => (false, destination)
  end.

Theorem inspecting_never_publishes {File : Type} (stage destination : option File) :
  publish_inspected true stage destination = (false, destination).
Proof. reflexivity. Qed.

Theorem inspected_publish_needs_completion_and_release {File : Type}
    claim (stage destination : option File) :
  fst (publish_inspected claim stage destination) = true ->
  claim = false /\ (exists complete, stage = Some complete) /\ destination = None.
Proof.
  destruct claim, stage, destination; cbn; intro H; try discriminate.
  repeat split. eexists; reflexivity.
Qed.

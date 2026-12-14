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

(* Provisioned exact peer trust and authenticated confidentiality are local
   observations at each endpoint. The payload does not depend on either key. *)
Definition remote_frame {Stream : Type} (stream : Stream) exact confidential :=
  if andb exact confidential then Some stream else None.

Definition remote_receive {Stream Key Result : Type} (frame : option Stream)
    exact confidential (key : option Key) (publish : Stream -> Key -> Result) : option Result :=
  match frame, key with
  | Some stream, Some local_key =>
      if andb exact confidential then Some (publish stream local_key) else None
  | _, _ => None
  end.

Theorem remote_frame_requires_exact_confidential_peer {Stream : Type}
    (stream : Stream) exact confidential :
  remote_frame stream exact confidential = Some stream ->
  exact = true /\ confidential = true.
Proof. destruct exact, confidential; cbn; intuition discriminate. Qed.

Theorem remote_receive_requires_both_peers_and_uses_local_key {Stream Key Result : Type}
    (stream : Stream) se sc re rc (key : option Key) (publish : Stream -> Key -> Result) result :
  remote_receive (remote_frame stream se sc) re rc key publish = Some result ->
  se = true /\ sc = true /\ re = true /\ rc = true /\
  exists local_key, key = Some local_key /\ publish stream local_key = result.
Proof.
  destruct se, sc, re, rc, key; cbn; try discriminate.
  intros E. injection E as E. repeat split. eexists; split; [reflexivity | exact E].
Qed.

Print Assumptions remote_frame_requires_exact_confidential_peer.
Print Assumptions remote_receive_requires_both_peers_and_uses_local_key.

(* Omitted configuration preserves the unprovisioned listener. An explicit
   but incomplete or invalid trust request must not start that listener. *)
Inductive listener_trust := Unprovisioned | Provisioned.

Definition configured_listener (credential : bool) (peers : option bool) (validated : bool) :=
  match credential, peers with
  | false, None => Some Unprovisioned
  | true, Some true => if validated then Some Provisioned else None
  | _, _ => None
  end.

Theorem explicit_trust_never_falls_back credential peers validated :
  configured_listener credential peers validated = Some Unprovisioned ->
  credential = false /\ peers = None.
Proof. destruct credential, peers as [[]|], validated; cbn; intuition discriminate. Qed.

Theorem provisioned_listener_requires_complete_validated_trust credential peers validated :
  configured_listener credential peers validated = Some Provisioned ->
  credential = true /\ peers = Some true /\ validated = true.
Proof. destruct credential, peers as [[]|], validated; cbn; intuition discriminate. Qed.

Print Assumptions explicit_trust_never_falls_back.
Print Assumptions provisioned_listener_requires_complete_validated_trust.

(* Select one source before loading its configuration. The presence of any
   explicit flag rules out file mode, even if its value equals a default. *)
Inductive launch_source := ConfigFile | ServerFlags.

Definition server_launch (file other_flags node_id bind : bool) :=
  match file, orb other_flags (orb node_id bind), andb node_id bind with
  | true, false, _ => Some ConfigFile
  | false, _, true => Some ServerFlags
  | _, _, _ => None
  end.

Theorem file_launch_reads_only_the_file other_flags node_id bind :
  server_launch true other_flags node_id bind = Some ConfigFile <->
  other_flags = false /\ node_id = false /\ bind = false.
Proof. destruct other_flags, node_id, bind; cbn; intuition discriminate. Qed.

Theorem flag_launch_requires_both_endpoint_flags other_flags node_id bind :
  server_launch false other_flags node_id bind = Some ServerFlags <->
  node_id = true /\ bind = true.
Proof. destruct other_flags, node_id, bind; cbn; intuition discriminate. Qed.

Print Assumptions file_launch_reads_only_the_file.
Print Assumptions flag_launch_requires_both_endpoint_flags.

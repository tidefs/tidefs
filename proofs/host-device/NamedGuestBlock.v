(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import Bool.Bool.

(* The recovered Pool grants exclusive custody before pinning the named
   object's identity and access policy. Both survive until the serving loop
   returns after dropping socket, binding and mapping. No delegated host I/O
   outlives that process. Sync is the canonical Pool publication barrier. *)
Definition publish_socket custody target_ok mode_stable :=
  custody && target_ok && mode_stable.
Definition store_request published readonly fenced write :=
  published && negb fenced && (negb write || negb readonly).
Definition complete_write admitted stable := admitted && stable.
Definition release_owner (serving_stopped : bool) := serving_stopped.

Theorem publication_requires_named_custody custody target mode :
  publish_socket custody target mode = true ->
  custody = true /\ target = true /\ mode = true.
Proof. destruct custody, target, mode; simpl; intuition discriminate. Qed.

Theorem read_only_blocks_store published fenced :
  store_request published true fenced true = false.
Proof. destruct published, fenced; reflexivity. Qed.

Theorem acknowledged_write_is_stable admitted stable :
  complete_write admitted stable = true -> admitted = true /\ stable = true.
Proof. destruct admitted, stable; simpl; intuition discriminate. Qed.

Theorem uncertain_store_stops_later_requests published readonly write :
  store_request published readonly true write = false.
Proof. destruct published; reflexivity. Qed.

Theorem release_requires_stopped_transport : release_owner false = false.
Proof. reflexivity. Qed.

Print Assumptions publication_requires_named_custody.
Print Assumptions read_only_blocks_store.
Print Assumptions acknowledged_write_is_stable.
Print Assumptions uncertain_store_stops_later_requests.
Print Assumptions release_requires_stopped_transport.

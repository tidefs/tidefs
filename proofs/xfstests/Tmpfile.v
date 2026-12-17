(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat.
Import ListNotations.

(* One O_TMPFILE|O_RDWR description, one destination name, no other actors.
   Distinguish a newly linkable anonymous inode from a previously named,
   last-unlinked inode. Only successful full writes at offset zero are in
   this row; they overwrite their prefix, not the rest of the file. *)
Inductive lifetime := Anonymous | Published | Detached | OnlyName.
Definition image := list nat.
Definition state := option (lifetime * image).
Definition fd_view (s : state) : option image := match s with
  | Some (Anonymous,b) | Some (Published,b) | Some (Detached,b) => Some b
  | _ => None end.
Definition name_view (s : state) : option image := match s with
  | Some (Published,b) | Some (OnlyName,b) => Some b | _ => None end.
(* In this exclusive fixture there is exactly one possible directory entry.
   A descriptor is not a hard link. No stat is possible once both are gone. *)
Definition link_count (s : state) : option nat := match s with
  | None => None | Some (Anonymous,_) | Some (Detached,_) => Some 0
  | Some (Published,_) | Some (OnlyName,_) => Some 1 end.
Theorem named_exactly_one s : link_count s = Some 1 <-> exists b, name_view s = Some b.
Proof.
  destruct s as [[l b]|]; [destruct l|]; cbn; split; try discriminate;
    try (intros [? E]; discriminate); eauto.
Qed.
Inductive op := OpenRW | OpenRO | Write (bytes : image) | Read | Publish | Close | Unlink.
Inductive reply := Done | Count (n : nat) | Data (bytes : image) | Invalid |
                   Unsupported | Exists | Missing | BadFD.
(* None as an outer result means an operation outside the one-object profile,
   never an errno from Linux. In particular a second OpenRW needs a new inode. *)
Definition step (supported : bool) (s : state) (o : op) : option (reply * state) :=
  match o,s with
  | OpenRO,_ => Some (Invalid,s)
  | OpenRW,None => if supported then Some (Done,Some (Anonymous,[])) else Some (Unsupported,None)
  | OpenRW,Some _ => None
  | Write b, Some (OnlyName,_) => Some (BadFD,s)
  | Write b, Some (l,old) => Some (Count (length b), Some (l,b ++ skipn (length b) old))
  | Read,_ => Some (match fd_view s with Some b => Data b | None => BadFD end,s)
  | Publish,Some (Anonymous,b) => Some (Done,Some (Published,b))
  | Publish,Some (Published,_) => Some (Exists,s)
  | Publish,Some (Detached,_) => Some (Missing,s)
  | Close,Some (Published,b) => Some (Done, Some (OnlyName,b))
  | Close,Some (Anonymous,_) | Close,Some (Detached,_) => Some (Done,None)
  | Unlink,Some (Published,b) => Some (Done,Some (Detached,b))
  | Unlink,Some (OnlyName,_) => Some (Done,None)
  | Unlink,_ => Some (Missing,s)
  | _,_ => Some (BadFD,s)
  end.
Theorem publish_exact p s t : step p s Publish = Some (Done,t) <->
  exists b, s = Some (Anonymous,b) /\ t = Some (Published,b).
Proof.
  destruct s as [[l b]|]; [destruct l|]; cbn; split;
    try (intros [c [E _]]; discriminate); try discriminate.
  - intros [= <-]. eauto.
  - intros [c [[= ->] ->]]. reflexivity.
Qed.
(* A zero link count alone conveys no publication permission. An anonymous
   file opened with O_EXCL is also not allowed to publish its first name. *)
Definition publish_with_flags (exclusive : bool) (s : state) : option (reply * state) :=
  if exclusive then Some (Missing,s) else step true s Publish.
Theorem publish_missing_when_exclusive exclusive s :
  exclusive = true -> publish_with_flags exclusive s = Some (Missing,s).
Proof. now intros ->. Qed.
Theorem publish_missing_when_detached exclusive b :
  publish_with_flags exclusive (Some (Detached,b)) = Some (Missing,Some (Detached,b)).
Proof. now destruct exclusive. Qed.

Theorem close_preserves_name p s t : step p s Close = Some (Done,t) ->
  fd_view t = None /\ name_view t = name_view s.
Proof. destruct s as [[l b]|]; [destruct l|]; cbn; intros E; inversion E; auto. Qed.
Theorem unlink_preserves_fd p s t : step p s Unlink = Some (Done,t) ->
  name_view t = None /\ fd_view t = fd_view s.
Proof. destruct s as [[l b]|]; [destruct l|]; cbn; intros E; inversion E; auto. Qed.
Theorem write_observations p s t b n : step p s (Write b) = Some (Count n,t) ->
  exists old, fd_view s = Some old /\ n = length b /\
    fd_view t = Some (b ++ skipn n old) /\
    name_view t = option_map (fun _ => b ++ skipn n old) (name_view s).
Proof.
  destruct s as [[l old]|]; [destruct l|]; cbn; intros E; inversion E; subst; eauto 8.
Qed.
Theorem refusal_unchanged p s o r t : step p s o = Some (r,t) ->
  (r = Invalid \/ r = Unsupported \/ r = Exists \/ r = Missing \/ r = BadFD) -> t = s.
Proof.
  destruct o, s as [[l b]|]; try destruct l; destruct p; cbn; intros E;
    try discriminate; injection E as <- <-; intuition discriminate.
Qed.

Record observation := Observe { result : reply; descriptor : option image; named : option image; nlinks : option nat }.
Fixpoint run p s ops : option (list observation) := match ops with
  | [] => Some []
  | o::rest => match step p s o with
    | None => None
    | Some (r,t) => option_map (cons (Observe r (fd_view t) (name_view t) (link_count t))) (run p t rest)
    end end.
Definition row b := [OpenRW; Write b; Read; Publish; Close; Unlink; OpenRO].
Theorem row_exact b : run true None (row b) = Some [
  Observe Done (Some []) None (Some 0);
  Observe (Count (length b)) (Some b) None (Some 0);
  Observe (Data b) (Some b) None (Some 0);
  Observe Done (Some b) (Some b) (Some 1);
  Observe Done None (Some b) (Some 1);
  Observe Done None None None;
  Observe Invalid None None None].
Proof. unfold row; cbn. now rewrite skipn_nil, app_nil_r. Qed.
Theorem unsupported_open : step false None OpenRW = Some (Unsupported,None).
Proof. reflexivity. Qed.

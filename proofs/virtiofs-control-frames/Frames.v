(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List NArith Bool Lia Strings.String Numbers.DecimalString.
Import ListNotations.
Local Open Scope N_scope.
(* One blocking stream, one frame at a time. Only the single-byte first
   recvmsg may carry a right. Never read beyond the declared frame. *)
Inductive cmd := GetFeatures | SetFeatures | Owner | Memory | Num | Addr | Base | GetBase | Kick | Call | ErrFd | GetProtocol | SetProtocol | Queues | Enable.
Definition all := [GetFeatures;SetFeatures;Owner;Memory;Num;Addr;Base;GetBase;Kick;Call;ErrFd;GetProtocol;SetProtocol;Queues;Enable].
Definition opcode c:N := match c with GetFeatures=>1|SetFeatures=>2|Owner=>3|Memory=>5|Num=>8|Addr=>9|Base=>10|GetBase=>11|Kick=>12|Call=>13|ErrFd=>14|GetProtocol=>15|SetProtocol=>16|Queues=>17|Enable=>18 end.
Definition size c:N := match c with GetFeatures|Owner|GetProtocol|Queues=>0|Memory|Addr=>40|_=>8 end.
Definition right c := match c with Memory|Kick|Call|ErrFd=>true|_=>false end.
Definition decode k := List.find (fun c=>opcode c =? k) all.
Theorem decode_known c : decode(opcode c)=Some c. Proof. destruct c;reflexivity. Qed.
Theorem unique_opcode a b : opcode a=opcode b -> a=b. Proof. destruct a,b;congruence || (cbn;congruence). Qed.
Theorem exact_right c : right c=true <-> c=Memory \/ c=Kick \/ c=Call \/ c=ErrFd. Proof. destruct c;cbn;intuition congruence. Qed.
Theorem bounded_body c : size c<=40. Proof. destruct c;cbn;lia. Qed.
Definition valid_header c flags length has := (flags=?1)&&(length=?size c)&&Bool.eqb has (right c).
Theorem header_exact c flags len has : valid_header c flags len has=true <-> flags=1 /\ len=size c /\ has=right c.
Proof. unfold valid_header;rewrite !andb_true_iff,!N.eqb_eq;destruct has,(right c);cbn;intuition congruence. Qed.
Record fragment := {length:N; rights:N}.
Fixpoint consume pending parts := match parts with []=>pending=?0 | p::t=>(0<?length p)&&(length p<=?pending)&&(rights p=?0)&&consume (pending-length p) t end.
Fixpoint total parts := match parts with []=>0 | p::t=>length p+total t end.
Theorem no_late_right_no_overread n parts : consume n parts=true -> Forall (fun p=>rights p=0 /\ 0<length p) parts /\ total parts=n.
Proof. revert n;induction parts as [|p t IH];intros n H;cbn in *. apply N.eqb_eq in H;split;[constructor|lia]. repeat rewrite andb_true_iff in H;destruct H as [[[A B] C] D];apply N.ltb_lt in A;apply N.leb_le in B;apply N.eqb_eq in C;specialize (IH _ D) as [F S];split;[constructor;auto|lia]. Qed.
Record phase := {owned:bool;features:bool;protocol:bool}.
Definition ready p := owned p && features p && protocol p.
Theorem setup_exact p : ready p=true <-> owned p=true /\ features p=true /\ protocol p=true. Proof. unfold ready;rewrite !andb_true_iff;tauto. Qed.
Open Scope string_scope.
Definition digits (n:N) := NilZero.string_of_uint (N.to_uint n).
Definition name c := match c with GetFeatures=>"GetFeatures"|SetFeatures=>"SetFeatures"|Owner=>"Owner"|Memory=>"Memory"|Num=>"Num"|Addr=>"Addr"|Base=>"Base"|GetBase=>"GetBase"|Kick=>"Kick"|Call=>"Call"|ErrFd=>"ErrFd"|GetProtocol=>"GetProtocol"|SetProtocol=>"SetProtocol"|Queues=>"Queues"|Enable=>"Enable" end.
Definition arm c := digits(opcode c)++" => Some((Cmd::"++name c++", "++digits(size c)++", "++(if right c then "true" else "false")++")), ".
Set Printing Width 2000.
Redirect "control-shape" Eval vm_compute in ("match code { "++String.concat "" (List.map arm all)++"_ => None }").

Inductive bit := Owned | Device | Protocol.
Definition bits := [Owned;Device;Protocol].
Definition set_bit p b := match b with Owned=>owned p|Device=>features p|Protocol=>protocol p end.
Theorem ready_program p : forallb (set_bit p) bits=ready p. Proof. destruct p as [[] [] []];reflexivity. Qed.
Definition field b := match b with Owned=>"self.owned"|Device=>"self.device"|Protocol=>"self.protocol" end.
Redirect "control-ready" Eval vm_compute in String.concat " && " (List.map field bits).
Inductive check := Version | Length | Attachment.
Definition checks := [Version;Length;Attachment].
Definition eval c flags len has g := match g with Version=>N.eqb flags 1|Length=>N.eqb len (size c)|Attachment=>Bool.eqb has (right c) end.
Theorem header_program c flags len has : forallb (eval c flags len has) checks=valid_header c flags len has.
Proof. unfold valid_header;cbn [checks forallb eval];destruct (N.eqb flags 1),(N.eqb len (size c)),(Bool.eqb has (right c));reflexivity. Qed.
Definition test_name g := match g with Version=>"word(4) == 1"|Length=>"word(8) == len"|Attachment=>"file.is_some() == right" end.
Redirect "control-header" Eval vm_compute in String.concat " && " (List.map test_name checks).

(* QEMU can read the same device offer after activation. Frame admission has
   already checked the header and rights; this is not a second SET_FEATURES.
   Once the worker retires, there is no live endpoint to answer the query. *)
Definition offer_command := GetFeatures.
Definition live_offer {A:Type} (offer:A) (live:bool) (c:cmd) :=
  if live && (N.eqb (opcode c) (opcode offer_command)) then Some offer else None.
Theorem live_offer_exact {A} (offer answer:A) live c :
  live_offer offer live c = Some answer <-> live = true /\ c = GetFeatures /\ answer = offer.
Proof. destruct live,c;cbn;intuition congruence. Qed.
Theorem offer_frame flags len fd : valid_header offer_command flags len fd = true <->
  flags = 1 /\ len = 0 /\ fd = false.
Proof. apply header_exact. Qed.
Redirect "live-feature-offer" Eval vm_compute in
  ("(matches!(budget, ControlBudget::Runtime) && matches!(f.cmd, Cmd::" ++ name offer_command ++ ")).then_some(DEVICE)").

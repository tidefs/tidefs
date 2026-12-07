
(** val app : 'a1 list -> 'a1 list -> 'a1 list **)

let rec app l m =
  match l with
  | [] -> m
  | a :: l1 -> a :: (app l1 m)

(** val sub : int -> int -> int **)

let rec sub = fun n m -> Stdlib.max 0 (n-m)

module Nat =
 struct
  (** val ltb : int -> int -> bool **)

  let ltb n m =
    (<=) (Stdlib.Int.succ n) m
 end

(** val map : ('a1 -> 'a2) -> 'a1 list -> 'a2 list **)

let rec map f = function
| [] -> []
| a :: l0 -> (f a) :: (map f l0)

(** val seq : int -> int -> int list **)

let rec seq start len =
  (fun fO fS n -> if n=0 then fO () else fS (n-1))
    (fun _ -> [])
    (fun len0 -> start :: (seq (Stdlib.Int.succ start) len0))
    len

(** val list_eq_dec : ('a1 -> 'a1 -> bool) -> 'a1 list -> 'a1 list -> bool **)

let rec list_eq_dec eq_dec l l' =
  match l with
  | [] -> (match l' with
           | [] -> true
           | _ :: _ -> false)
  | a :: l0 ->
    (match l' with
     | [] -> false
     | a0 :: l1 -> if eq_dec a a0 then list_eq_dec eq_dec l0 l1 else false)

(** val existsb : ('a1 -> bool) -> 'a1 list -> bool **)

let rec existsb f = function
| [] -> false
| a :: l0 -> (||) (f a) (existsb f l0)

type name =
| Depth of int
| Self
| Absent

type node =
| File of int
| Link of name
| Missing

type result =
| Hit of int
| Eloop
| Noent
| Other

(** val layout : int -> int -> name -> node **)

let layout width id = function
| Depth n0 ->
  ((fun fO fS n -> if n=0 then fO () else fS (n-1))
     (fun _ -> File id)
     (fun n -> if Nat.ltb n width then Link (Depth n) else Missing)
     n0)
| Self -> Link Self
| Absent -> Missing

(** val follow : int -> (name -> node) -> name -> result **)

let rec follow fuel lookup p =
  match lookup p with
  | File id -> Hit id
  | Link q ->
    ((fun fO fS n -> if n=0 then fO () else fS (n-1))
       (fun _ -> Eloop)
       (fun k -> follow k lookup q)
       fuel)
  | Missing -> Noent

(** val query : int -> name list **)

let query w =
  app (map (fun x -> Depth x) (seq (Stdlib.Int.succ 0) w)) (Self :: [])

(** val observation : int -> int -> int -> result list **)

let observation w id k =
  map (follow k (layout w id)) (query w)

(** val result_eq : result -> result -> bool **)

let result_eq a b =
  match a with
  | Hit id -> (match b with
               | Hit id0 -> (=) id id0
               | _ -> false)
  | Eloop -> (match b with
              | Eloop -> true
              | _ -> false)
  | Noent -> (match b with
              | Noent -> true
              | _ -> false)
  | Other -> (match b with
              | Other -> true
              | _ -> false)

(** val agrees : result list -> result list -> bool **)

let agrees a b =
  if list_eq_dec result_eq a b then true else false

(** val accepts : int -> int -> result list -> bool **)

let accepts w id seen =
  existsb (fun k -> agrees seen (observation w id k))
    (seq (Stdlib.Int.succ 0) (sub w (Stdlib.Int.succ 0)))

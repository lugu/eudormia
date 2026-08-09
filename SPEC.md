# **Eudormia: OpenWrt Router Network Control Requirements V7**

## **1. Context and Use Case**

Eudormia is a family-oriented network control application designed to run autonomously on an OpenWrt router. It provides administrators with a highly accessible web interface to manage internet access. The primary objective is to offer robust, easy-to-configure scheduling that maintains seamless usage for authorized devices, encouraging real-world human connection and presence.


## **2. Requirements and Implementation Guidelines**

The following requirements include context to guide development decisions and resolve potential conflicts during implementation.


### **2.1. Zero-Configuration Network Detection**

- **Requirement:** Automatically distinguish between WAN and LAN ports without manual configuration.

- **Context:** Simplifies deployment on various OpenWrt router models.

- **Implementation Hint:** Analyze the routing table to identify the default gateway or parse firewall zones in /etc/config/network.


### **2.2. Reliable Device Identification**

- **Requirement:** Traffic control applies to all outgoing traffic (no-incoming traffic) with exceptions. Exceptions must be bound to MAC addresses.

- **Context:** IP addresses can be dynamically reassigned. MAC addresses provide a consistent hardware-level identifier to prevent circumvention.

- **Implementation Hint:** Retrieve connected device lists by parsing /tmp/dhcp.leases or /proc/net/arp.


### **2.3. Tiered Authentication System**

The web interface must support three security states to balance accessibility and security.

| Mode           | Requirement                               | Implementation Hint                                                           |
| -------------- | ----------------------------------------- | ----------------------------------------------------------------------------- |
| None (Default) | No authorization required.                | Suitable for initial setup on secure LAN environments.                        |
| 4-Digit PIN    | Accessible discovery option.              | Enforce a 1-second delay between attempts (approx. 2.5 hours to brute-force). |
| Password       | Alphanumeric string for maximum security. | Replaces the 8-digit PIN option to mitigate brute-force attacks effectively.  |


### **2.4. Global Scheduling with Exceptions**

- **Requirement:** A single, global internet access schedule applies to all network traffic by default. Specific exception rules can be added.

- **Context:** Establishes a baseline rule while allowing targeted bypasses.

- **Implementation Hint:** Manage firewall rules that apply to general LAN traffic. Insert higher-priority exception rules targeting specific MAC addresses.


### **2.5. Ephemeral On-Demand Access ("One-Offs")**

- **Requirement:** Provide a time-bounded temporary access window (e.g., 5 minutes) upon request, strictly terminating connectivity when the timer expires. Impose a 10 min cool down period of blocked traffic for 10 min afterward.

- **Context:** Allows necessary short tasks (e.g., looking up quick information) without granting continuous access or encouraging prolonged online sessions.


### **2.6. Agentless Network-Level Operation**

- **Requirement:** The system operate at the network level on the router, requiring zero agent installation or software configuration on target devices.

- **Context:** Eliminates onboarding friction and prevents users from disabling controls locally on client devices.

- **Implementation Hint:** Intercept and filter IP traffic at Layer 2/Layer 3 within the OpenWrt forwarding chain using nftables or iptables tc.


### **2.7. Technology Stack Constraints**

- **Requirement:** The application must be implemented exclusively in Rust.

- **Context:** OpenWrt routers feature constrained hardware resources (RAM, Flash storage, CPU). Statically compiled binaries without heavy runtime dependencies are mandatory for efficiency, portability, and cross-compilation target stability (e.g., MIPS, ARM, x86).

- **Implementation Hint:** Produce a single self-contained binary containing both the HTTP server and system management logic to minimize runtime footprint on the router filesystem.


### **2.8. Passive Event-Driven Architecture and Zero Idle Resource Consumption**

- **Requirement:** The program must operate on a passive, event-driven model without active polling loops. It must consume zero CPU cycles and minimal memory while at rest.

- **Context:** Maximizes hardware efficiency and minimizes power consumption on embedded router hardware. Activity occurs purely reactively upon receiving network events, web requests, or timer expirations.

- **Implementation Hint:** Use OS-level asynchronous event notifications (e.g., netlink sockets for network events, epoll/kqueue for async I/O, and kernel timers for ephemeral expiration). Avoid sleep() polling loops.


### **2.9. Project Infrastructure & Domain Registration**

- **Requirement:** Register and secure the domain name eudormia.org for official project communication, documentation, and web portal routing.

- **Context:** Establishes official identity and provides a dedicated domain for open-source project hosting, distribution, and local DNS redirection.

- **Implementation Hint:** I already have a namecheap account.


## **3. Project Milestones**

The development of the project is structured into four distinct milestones:


### **Milestone 1: Configuration File & Full Traffic Blocking**

- **Configuration File:** Implementation of a configuration file defining scheduled time slots in a calendar.

- **Global Blocking:** During the specified calendar time slots, the application strictly blocks 100% of network traffic.


### **Milestone 2: Graphical Web Interface (UI)**

- **Web Interface:** Design and implementation of a web interface representing the interactive calendar.

- **Calendar Management:** Allow users to easily update schedules and add/remove blocking periods directly via the UI.


### **Milestone 3: On-Demand Access Mode & IP Exclusions**

- **Intermittent On-Demand Access (5 min ON / 10 min OFF):** During a scheduled blocking period, traffic is no longer cut continuously. When a connection attempt occurs, access is granted for **5 minutes** and then automatically cut off. A new 5-minute session becomes available **10 minutes later**.

- **Device Exclusions:** Ability to exclude specific IP addresses from calendar blocking rules.


### **Milestone 4: PIN Security & System Control Options**

- **PIN Authentication:** Optional configuration of a 4-digit PIN code to secure web interface access.

- **UI Action Buttons:**

* **Stop Permanently:** Permanently disables traffic control (allows all traffic).

* **Pause (3 Hours):** Temporarily suspends control and allows all traffic for a duration of 3 hours.

* **Reset / Debug:** Reinitializes the application, tearing down and reapplying network filters properly while verifying rule compliance.


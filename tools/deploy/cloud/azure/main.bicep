// Impromptu 1-click Azure Free Tier template (specs/cloud.md §2.4).
// Source of truth for tools/deploy/cloud/azure/azuredeploy.json.

@description('Azure region for all resources.')
param location string = resourceGroup().location

@description('Virtual machine and resource name prefix.')
@minLength(2)
@maxLength(30)
param vmName string = 'impromptu'

@description('Free-tier VM size (1 GiB RAM). Standard_B1s is the default; v2 SKUs are provided for regions restricting B1s placement (verify active free-tier eligibility).')
@allowed([
  'Standard_B1s'
  'Standard_B2pts_v2'
  'Standard_B2ats_v2'
])
param vmSize string = 'Standard_B1s'

@description('OS managed disk size in GiB (33-64 GiB maps to Azure 12-month free-tier P6 Premium_LRS; <=32 GiB is billable P4).')
@minValue(33)
@maxValue(64)
param osDiskSizeGB int = 64

@description('OS managed disk storage account type. Strictly pinned to Premium_LRS (tier P6) to match Azure 12-month free-tier allowance.')
@allowed([
  'Premium_LRS'
])
param osDiskStorageAccountType string = 'Premium_LRS'

@description('OS disk behavior when the VM is deleted (Detach retains /var/lib/impromptu).')
@allowed([
  'Detach'
  'Delete'
])
param osDiskDeleteOption string = 'Detach'

@description('PostgreSQL 16 mode: local (tuned PG 16 on VM) or flexible (Free-Tier Standard_B1ms 32 GiB Flexible Server).')
@allowed([
  'local'
  'flexible'
])
param postgresMode string = 'local'

@description('Networking for Flexible Server: vm-ip-only ($0.00/mo, locked to VM /32) or private-vnet (adds ~$0.50/mo Private DNS Zone).')
@allowed([
  'vm-ip-only'
  'private-vnet'
])
param flexibleNetworkMode string = 'vm-ip-only'

@description('Initial bootstrap password for Flexible Server (required only when postgresMode is flexible; rotated on first boot to a fresh 32-byte CSPRNG password in 0600 postgres.env).')
@secure()
param postgresAdminPassword string = ''

@description('Optional one-off Tailscale auth key. Non-empty selects Mode A (0 public inbound ports); empty selects Mode B (Auto-TLS on 80/443 + one-time pairing link).')
@secure()
param tailscaleAuthKey string = ''

@description('Tailscale MagicDNS hostname label for Mode A.')
@minLength(1)
@maxLength(32)
param tailscaleHostname string = 'imp'

@description('Optional exact tailnet login pin for shared/org tailnets.')
@maxLength(254)
param tailscaleOwnerLogin string = ''

@description('Optional custom domain for Mode B Auto-TLS.')
@maxLength(253)
param domainName string = ''

@description('Optional email address for a $1.00 USD/month Azure budget alert (80% actual, 100% forecasted).')
@maxLength(254)
param budgetAlertEmail string = ''

@description('UTC start date (first day of current month, yyyy-MM-01) for the optional monthly budget.')
param budgetStartDate string = utcNow('yyyy-MM-01')

@description('Optional SSH public key for ARM Linux schema compliance. When empty, a provably keyless SHA-256-derived Ed25519 point is supplied and immediately deleted by cloud-init while sshd is masked and 22/tcp stays closed.')
param adminPublicKey string = ''

var releaseTag = 'v0.0.1'
var releaseBaseUrl = 'https://github.com/danielsuo/impromptu/releases'
var cloudBundleSha256 = 'e40f0663975c70eae18fca0f4b223027d3f9fcc3086eb12e9638e6e032c3c644'
var cloudInitStage0Template = loadTextContent('../cloud-init-stage0.yaml.tmpl')

var adminUsername = 'impadmin'
// Nothing-up-my-sleeve prime-order Ed25519 public key whose 32 raw bytes equal
// SHA-256("impromptu-azure-discarded-ssh-key-v1:4"); no private key exists.
// Removed immediately on first boot and ssh.service/ssh.socket are masked.
var discardedNumsSshKey = 'ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAINe60Q/yQH+1Aqhov76/LcsB6NvIGWrfmpj6JwqX+jU4 impromptu-discarded-nums-v1'
var hasAdminSshKey = !empty(adminPublicKey)
var effectiveAdminPublicKey = hasAdminSshKey ? adminPublicKey : discardedNumsSshKey

var useTailscale = !empty(tailscaleAuthKey)
var connectMode = useTailscale ? 'tailscale' : 'pairing'
var useFlexible = postgresMode == 'flexible'
var usePrivateVnet = useFlexible && flexibleNetworkMode == 'private-vnet'
var useVmIpFirewall = useFlexible && flexibleNetworkMode == 'vm-ip-only'
var hasBudgetAlert = !empty(budgetAlertEmail)
var imageSku = vmSize == 'Standard_B2pts_v2' ? 'server-arm64' : 'server'

var vnetName = '${vmName}-vnet'
var vmSubnetName = 'imp-vm-subnet'
var pgSubnetName = 'imp-pg-subnet'
var nsgName = '${vmName}-nsg'
var publicIpName = '${vmName}-pip'
var nicName = '${vmName}-nic'
var pgServerName = 'imp-pg-${uniqueString(resourceGroup().id, vmName)}'
var pgPrivateDnsZoneName = 'private.postgres.database.azure.com'
var pgFqdn = usePrivateVnet ? '${pgServerName}.${pgPrivateDnsZoneName}' : '${pgServerName}.postgres.database.azure.com'
var dbHost = useFlexible ? pgFqdn : ''
var dbPasswordB64 = useFlexible ? base64(postgresAdminPassword) : ''

var stage0_01 = replace(cloudInitStage0Template, '{{IMP_CLOUD_PROVIDER}}', 'azure')
var stage0_02 = replace(stage0_01, '{{IMP_CONNECT_MODE}}', connectMode)
var stage0_03 = replace(stage0_02, '{{IMP_POSTGRES_MODE}}', postgresMode)
var stage0_04 = replace(stage0_03, '{{IMP_EGRESS_CAP_MB}}', '15360')
var stage0_05 = replace(stage0_04, '{{IMP_EGRESS_CONSERVE}}', 'false')
var stage0_06 = replace(stage0_05, '{{IMP_FREE_TIER_EXPIRES_MONTHS}}', '12')
var stage0_07 = replace(stage0_06, '{{IMP_RELEASE_TAG}}', releaseTag)
var stage0_08 = replace(stage0_07, '{{IMP_RELEASE_BASE_URL}}', releaseBaseUrl)
var stage0_09 = replace(stage0_08, '{{IMP_CLOUD_BUNDLE_SHA256}}', cloudBundleSha256)
var stage0_10 = replace(stage0_09, '{{IMP_TS_HOSTNAME}}', tailscaleHostname)
var stage0_11 = replace(stage0_10, '{{IMP_DB_HOST}}', dbHost)
var stage0_12 = replace(stage0_11, '{{IMP_DB_PORT}}', '5432')
var stage0_13 = replace(stage0_12, '{{IMP_DB_NAME}}', 'impromptu')
var stage0_14 = replace(stage0_13, '{{IMP_DB_USER}}', 'impromptu')
var stage0_15 = replace(stage0_14, '{{IMP_DISK_CLASS}}', 'ssd')
var stage0_16 = replace(stage0_15, '{{IMP_ADMIN_SSH_KEY_PROVIDED}}', hasAdminSshKey ? 'true' : 'false')
var stage0_17 = replace(stage0_16, '{{IMP_TS_AUTH_KEY_B64}}', base64(tailscaleAuthKey))
var stage0_18 = replace(stage0_17, '{{IMP_DB_PASSWORD_B64}}', dbPasswordB64)
var stage0_19 = replace(stage0_18, '{{IMP_DATABASE_URL_B64}}', '')
var stage0_20 = replace(stage0_19, '{{IMP_CFN_SIGNAL_URL_B64}}', '')
var stage0_21 = replace(stage0_20, '{{IMP_PUBLIC_DOMAIN_B64}}', base64(domainName))
var renderedCloudInit = replace(stage0_21, '{{IMP_TS_OWNER_LOGIN_B64}}', base64(tailscaleOwnerLogin))

var pairingSecurityRules = [
  {
    name: 'AllowHttpAcme'
    properties: {
      priority: 100
      direction: 'Inbound'
      access: 'Allow'
      protocol: 'Tcp'
      sourcePortRange: '*'
      destinationPortRange: '80'
      sourceAddressPrefix: '*'
      destinationAddressPrefix: '*'
      description: 'ACME HTTP-01 and 308 redirect to HTTPS'
    }
  }
  {
    name: 'AllowHttps'
    properties: {
      priority: 110
      direction: 'Inbound'
      access: 'Allow'
      protocol: 'Tcp'
      sourcePortRange: '*'
      destinationPortRange: '443'
      sourceAddressPrefix: '*'
      destinationAddressPrefix: '*'
      description: 'Caddy Auto-TLS HTTPS'
    }
  }
]

var baseSubnets = [
  {
    name: vmSubnetName
    properties: {
      addressPrefix: '10.42.1.0/24'
      networkSecurityGroup: {
        id: nsg.id
      }
    }
  }
]

var pgDelegatedSubnets = [
  {
    name: pgSubnetName
    properties: {
      addressPrefix: '10.42.2.0/24'
      delegations: [
        {
          name: 'postgres-flexible-delegation'
          properties: {
            serviceName: 'Microsoft.DBforPostgreSQL/flexibleServers'
          }
        }
      ]
    }
  }
]

resource nsg 'Microsoft.Network/networkSecurityGroups@2024-01-01' = {
  name: nsgName
  location: location
  properties: {
    securityRules: useTailscale ? [] : pairingSecurityRules
  }
}

resource vnet 'Microsoft.Network/virtualNetworks@2024-01-01' = {
  name: vnetName
  location: location
  properties: {
    addressSpace: {
      addressPrefixes: [
        '10.42.0.0/16'
      ]
    }
    subnets: usePrivateVnet ? concat(baseSubnets, pgDelegatedSubnets) : baseSubnets
  }
}

resource publicIp 'Microsoft.Network/publicIPAddresses@2024-01-01' = {
  name: publicIpName
  location: location
  sku: {
    name: 'Standard'
    tier: 'Regional'
  }
  properties: {
    publicIPAllocationMethod: 'Static'
    publicIPAddressVersion: 'IPv4'
  }
}

resource nic 'Microsoft.Network/networkInterfaces@2024-01-01' = {
  name: nicName
  location: location
  properties: {
    networkSecurityGroup: {
      id: nsg.id
    }
    ipConfigurations: [
      {
        name: 'ipconfig1'
        properties: {
          privateIPAllocationMethod: 'Dynamic'
          subnet: {
            id: resourceId('Microsoft.Network/virtualNetworks/subnets', vnetName, vmSubnetName)
          }
          publicIPAddress: {
            id: publicIp.id
          }
        }
      }
    ]
  }
  dependsOn: [
    vnet
  ]
}

resource pgPrivateDnsZone 'Microsoft.Network/privateDnsZones@2020-06-01' = if (usePrivateVnet) {
  name: pgPrivateDnsZoneName
  location: 'global'
}

resource pgPrivateDnsLink 'Microsoft.Network/privateDnsZones/virtualNetworkLinks@2020-06-01' = if (usePrivateVnet) {
  parent: pgPrivateDnsZone
  name: '${vmName}-pg-dns-link'
  location: 'global'
  properties: {
    registrationEnabled: false
    virtualNetwork: {
      id: vnet.id
    }
  }
}

resource pgServer 'Microsoft.DBforPostgreSQL/flexibleServers@2024-08-01' = if (useFlexible) {
  name: pgServerName
  location: location
  sku: {
    name: 'Standard_B1ms'
    tier: 'Burstable'
  }
  properties: {
    createMode: 'Default'
    version: '16'
    administratorLogin: 'impromptu'
    administratorLoginPassword: postgresAdminPassword
    authConfig: {
      activeDirectoryAuth: 'Disabled'
      passwordAuth: 'Enabled'
    }
    storage: {
      storageSizeGB: 32
      autoGrow: 'Disabled'
    }
    backup: {
      backupRetentionDays: 7
      geoRedundantBackup: 'Disabled'
    }
    highAvailability: {
      mode: 'Disabled'
    }
    network: usePrivateVnet
      ? {
          publicNetworkAccess: 'Disabled'
          delegatedSubnetResourceId: resourceId('Microsoft.Network/virtualNetworks/subnets', vnetName, pgSubnetName)
          privateDnsZoneArmResourceId: pgPrivateDnsZone.id
        }
      : {
          publicNetworkAccess: 'Enabled'
        }
  }
  dependsOn: [
    vnet
    pgPrivateDnsLink
  ]
}

resource pgPasswordEncryption 'Microsoft.DBforPostgreSQL/flexibleServers/configurations@2024-08-01' = if (useFlexible) {
  parent: pgServer
  name: 'password_encryption'
  properties: {
    value: 'scram-sha-256'
    source: 'user-override'
  }
}

resource pgRequireTls 'Microsoft.DBforPostgreSQL/flexibleServers/configurations@2024-08-01' = if (useFlexible) {
  parent: pgServer
  name: 'require_secure_transport'
  properties: {
    value: 'on'
    source: 'user-override'
  }
}

resource pgDatabase 'Microsoft.DBforPostgreSQL/flexibleServers/databases@2024-08-01' = if (useFlexible) {
  parent: pgServer
  name: 'impromptu'
  properties: {
    charset: 'UTF8'
    collation: 'C.utf8'
  }
}

resource pgFirewallVmOnly 'Microsoft.DBforPostgreSQL/flexibleServers/firewallRules@2024-08-01' = if (useVmIpFirewall) {
  parent: pgServer
  name: 'allow-impromptu-vm-only'
  properties: {
    startIpAddress: publicIp.properties.ipAddress
    endIpAddress: publicIp.properties.ipAddress
  }
}

resource vm 'Microsoft.Compute/virtualMachines@2024-03-01' = {
  name: vmName
  location: location
  tags: {
    'impromptu-disk-tier': 'P6'
    'impromptu-connect-mode': connectMode
    'impromptu-postgres-mode': postgresMode
  }
  properties: {
    hardwareProfile: {
      vmSize: vmSize
    }
    osProfile: {
      computerName: vmName
      adminUsername: adminUsername
      customData: base64(renderedCloudInit)
      linuxConfiguration: {
        disablePasswordAuthentication: true
        ssh: {
          publicKeys: [
            {
              path: '/home/${adminUsername}/.ssh/authorized_keys'
              keyData: effectiveAdminPublicKey
            }
          ]
        }
      }
    }
    storageProfile: {
      imageReference: {
        publisher: 'Canonical'
        offer: 'ubuntu-24_04-lts'
        sku: imageSku
        version: 'latest'
      }
      osDisk: {
        name: '${vmName}-osdisk'
        createOption: 'FromImage'
        caching: 'ReadWrite'
        diskSizeGB: osDiskSizeGB
        deleteOption: osDiskDeleteOption
        managedDisk: {
          storageAccountType: osDiskStorageAccountType
        }
      }
    }
    networkProfile: {
      networkInterfaces: [
        {
          id: nic.id
        }
      ]
    }
  }
  dependsOn: [
    pgServer
    pgPasswordEncryption
    pgRequireTls
    pgDatabase
    pgFirewallVmOnly
  ]
}

resource monthlyBudget 'Microsoft.Consumption/budgets@2023-11-01' = if (hasBudgetAlert) {
  name: '${vmName}-free-tier-1usd'
  properties: {
    category: 'Cost'
    amount: 1
    timeGrain: 'Monthly'
    timePeriod: {
      startDate: budgetStartDate
    }
    notifications: {
      actual_80: {
        enabled: true
        operator: 'GreaterThan'
        threshold: 80
        thresholdType: 'Actual'
        contactEmails: [
          budgetAlertEmail
        ]
      }
      forecasted_100: {
        enabled: true
        operator: 'GreaterThan'
        threshold: 100
        thresholdType: 'Forecasted'
        contactEmails: [
          budgetAlertEmail
        ]
      }
    }
  }
}

output workbenchUrl string = useTailscale
  ? 'https://${tailscaleHostname}.<tailnet>.ts.net'
  : 'az vm run-command invoke --resource-group ${resourceGroup().name} --name ${vmName} --command-id RunShellScript --scripts "if [ -s /run/impromptu-pairing/pairing_url ]; then cat /run/impromptu-pairing/pairing_url && shred -u /run/impromptu-pairing/pairing_url; else sudo -u imp /var/lib/impromptu/slots/current/bin/imp pair --cloud-bootstrap --regenerate --config /var/lib/impromptu/config/config.toml; fi"'

output connectMode string = connectMode

output postgresMode string = postgresMode

output freeTierNotice string = 'Free for 1 always-on instance per eligible account (12 months from Azure Free Account signup; 64 GiB P6 Premium_LRS disk; verify active eligibility in Azure Cost Management). Opt-in private-vnet adds ~$0.50/mo for a Private DNS Zone. Delete the resource group to remove all resources.'
